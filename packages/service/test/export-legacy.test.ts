// Legacy exporter fixture test: reads a small old-style installation and checks the intermediate
// folder (manifest, users, chats, memory, skills, artifacts, tasks and unsupported reporting).
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { exportLegacy } from '../src/export-legacy.ts';

function write(file: string, text: string): void {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, text);
}

test('exportLegacy packs users, chats, memory, skills, tasks, artifacts and secrets', () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'icarus-export-test-'));
  const data = path.join(root, 'data');
  const out = path.join(root, 'out');
  try {
    const config = `host: 127.0.0.1
port: 18081
apiKey: legacy-key
dataDir: ${data}
userLanguage: en
sessionIdleMinutes: 30
models:
  - provider: deepinfra
    id: deepseek-ai/DeepSeek-V4.1-Flash
    thinking: medium
    tier: strong
  - provider: deepinfra
    id: deepseek-ai/DeepSeek-V4.1-Flash
    thinking: low
    tier: fast
auth:
  deepinfra: sk-test
speech:
  provider: deepinfra
  model: openai/whisper-large-v3
env:
  TZ: Europe/Dublin
users:
  - id: alice
    admin: true
  - id: bob
telegram:
  token: "123:token"
  mapping:
    "@alice_tg": alice
`;
    const configPath = path.join(root, 'config.yaml');
    write(configPath, config);
    write(path.join(data, 'users/alice/workspaces/.icarus/profile.json'), 'language: en\nuiLanguage: en\n');
    write(
      path.join(data, 'users/alice/workspaces/.icarus/memory/identity.md'),
      '---\ndescription: who Alice is\n---\n- Alice lives in Berlin.\n',
    );
    write(
      path.join(data, 'users/alice/folders.json'),
      JSON.stringify({ folders: [{ id: 'f-work', name: 'Work', createdAt: '2026-11-01T10:00:00Z', collapsed: true }] }),
    );
    write(
      path.join(data, 'users/alice/scheduled-tasks.json'),
      JSON.stringify({
        tasks: [{
          id: 'task-1',
          name: 'Digest',
          prompt: 'Summarize the news.',
          repeat: { kind: 'daily', time: '08:30' },
          enabled: true,
          createdAt: '2026-11-02T10:00:00Z',
          nextRunAt: '2026-12-20T08:30:00Z',
        }],
      }),
    );
    write(
      path.join(data, 'users/alice/chats.json'),
      JSON.stringify({
        chats: [{
          id: 'web-1',
          title: 'Berlin plans',
          createdAt: '2026-11-10T10:00:00Z',
          channel: 'web',
          workspace: 'talk',
          conversationId: 'web-1',
          folder: 'f-work',
          sessions: [{ sessionId: 'sess-1', startedAt: '2026-11-10T10:00:00Z' }],
        }],
      }),
    );
    write(
      path.join(data, 'users/alice/workspaces/.icarus/sessions/2026-11-10T10-00-00-000Z_sess-1.jsonl'),
      `${JSON.stringify({
        type: 'message',
        message: {
          role: 'user',
          content: 'Look\n\n[\u041f\u043e\u043b\u044c\u0437\u043e\u0432\u0430\u0442\u0435\u043b\u044c \u043f\u0440\u0438\u043b\u043e\u0436\u0438\u043b \u0444\u0430\u0439\u043b\u044b, \u043e\u043d\u0438 \u0443\u0436\u0435 \u043b\u0435\u0436\u0430\u0442 \u043d\u0430 \u0434\u0438\u0441\u043a\u0435:\n- /workspaces/.icarus/incoming/photo.jpg]',
          timestamp: 1762768800000,
        },
      })}\n${JSON.stringify({
        type: 'message',
        message: { role: 'assistant', content: [{ type: 'text', text: 'Nice.' }], timestamp: 1762768860000 },
      })}\n`,
    );
    write(path.join(data, 'users/alice/workspaces/.icarus/incoming/photo.jpg'), 'image-bytes');
    write(
      path.join(data, 'users/alice/pi-agent/skills/pirate/SKILL.md'),
      '---\nname: pirate\ndescription: Speak like a pirate.\n---\n\nStart with Arrr.\n',
    );
    write(
      path.join(data, 'artifacts/trip/index.html'),
      '<article><h1>Trip</h1></article>',
    );
    write(
      path.join(data, 'artifacts/trip/.folder-acl.json'),
      JSON.stringify({
        version: 1,
        owner: 'alice',
        acl: { me: 'admin', family: 'read' },
        createdAt: '2026-11-15T10:00:00Z',
        updatedAt: '2026-11-15T10:00:00Z',
      }),
    );
    write(path.join(data, 'artifacts/notes/index.md'), '# Notes\n');
    write(
      path.join(data, 'artifacts/notes/.folder-acl.json'),
      JSON.stringify({
        version: 1,
        owner: 'alice',
        acl: { me: 'admin', family: 'none' },
        createdAt: '2026-11-15T10:00:00Z',
        updatedAt: '2026-11-15T10:00:00Z',
      }),
    );

    const result = exportLegacy(configPath, out, { includeSecrets: true });
    const manifest = result.manifest as {
      format: string;
      version: number;
      counts: Record<string, number>;
      unsupported: Array<{ kind: string; source: string }>;
      notes?: string[];
    };
    assert.equal(manifest.format, 'icarus-legacy-export');
    assert.equal(manifest.version, 1);
    assert.equal(manifest.counts.users, 2);
    assert.equal(manifest.counts.chats, 1);
    assert.equal(manifest.counts.messages, 2);
    assert.equal(manifest.counts.chatAttachments, 1);
    assert.equal(manifest.counts.memoryFiles, 1);
    assert.equal(manifest.counts.skills, 1);
    assert.equal(manifest.counts.artifacts, 1);
    assert.equal(manifest.counts.artifactsSkipped, 1);
    assert.equal(manifest.counts.scheduledTasks, 1);
    assert.ok(manifest.unsupported.some((item) => item.kind === 'artifact' && item.source === 'notes'));

    const installation = JSON.parse(fs.readFileSync(path.join(out, 'installation.json'), 'utf8'));
    assert.equal(installation.users[0].externalId, 'alice');
    assert.equal(installation.users[0].role, 'admin');
    assert.equal(installation.users[0].telegram, 'alice_tg');
    assert.equal(installation.modelRoles.main.effort, 'medium');
    assert.equal(installation.modelRoles.cheap.effort, 'low');
    assert.equal(installation.modelRoles.transcription.model, 'openai/whisper-large-v3');
    assert.equal(installation.timezone, 'Europe/Dublin');
    assert.equal(installation.providers[0].kind, 'deepinfra');
    assert.ok(
      installation.providers[0].models.some(
        (model: { id: string; kind: string }) =>
          model.id === 'openai/whisper-large-v3' && model.kind === 'transcription',
      ),
    );

    const secrets = JSON.parse(fs.readFileSync(path.join(out, 'secrets.json'), 'utf8'));
    assert.equal(secrets.providers.deepinfra, 'sk-test');
    assert.equal(secrets.telegramBotToken, undefined);
    assert.ok(
      (manifest.notes ?? []).some((note: string) =>
        note.includes('Telegram bot token is not migrated'),
      ),
    );

    const chat = JSON.parse(fs.readFileSync(path.join(out, 'users/alice/chats/web-1/chat.json'), 'utf8'));
    assert.equal(chat.title, 'Berlin plans');
    assert.equal(chat.folder, 'f-work');
    assert.equal(chat.attachments.length, 1);
    assert.ok(fs.existsSync(path.join(out, 'users/alice/chats/web-1/attachments/0-photo.jpg')));
    assert.ok(fs.existsSync(path.join(out, 'users/alice/memory/files/identity.md')));
    assert.ok(fs.existsSync(path.join(out, 'artifacts/trip/index.html')));
    assert.ok(fs.existsSync(path.join(out, 'artifacts/trip/files/')) === false); // no extra files in this fixture
    assert.ok(fs.existsSync(path.join(out, 'users/bob/folders.json')));
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});
