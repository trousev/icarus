// The providers screen: the AI capabilities section of the panel. A provider is an address
// pi may talk to; its key is stored sealed and never comes back to the panel — only the last
// four characters do.

import { useEffect, useState } from 'react';
import { CheckIcon, ChevronDownIcon, PlusIcon, SearchIcon, XIcon } from './Icons';
import { tr, trn } from './i18n';
import {
  activateProvider,
  createProvider,
  deleteProvider,
  listProviders,
  updateProvider,
  type ProviderSummary,
} from './api';

type Template = {
  key: string;
  label: () => string;
  url: string;
  /// What a key of this provider looks like; empty means "anything long enough".
  prefix: string;
  models: string[];
  custom?: boolean;
};

const OPENAI: Template = {
  key: 'openai',
  label: () => 'OpenAI',
  url: 'https://api.openai.com/v1',
  prefix: 'sk-',
  models: ['gpt-4o', 'gpt-4o-mini', 'o3', 'o4-mini'],
};

/// Any OpenAI-compatible host: the model ids are typed by hand.
const CUSTOM: Template = {
  key: 'custom',
  label: () => tr('Custom URL…'),
  url: '',
  prefix: '',
  models: [],
  custom: true,
};

/// The providers the panel knows, with the default address and a model catalog each.
const TEMPLATES: Template[] = [
  OPENAI,
  {
    key: 'anthropic',
    label: () => 'Anthropic',
    url: 'https://api.anthropic.com',
    prefix: 'sk-ant-',
    models: ['claude-sonnet-4', 'claude-opus-4', 'claude-haiku-3.5'],
  },
  {
    key: 'google',
    label: () => 'Google Gemini',
    url: 'https://generativelanguage.googleapis.com',
    prefix: 'AIza',
    models: ['gemini-2.5-pro', 'gemini-2.5-flash', 'gemini-2.5-flash-lite'],
  },
  {
    key: 'mistral',
    label: () => 'Mistral',
    url: 'https://api.mistral.ai/v1',
    prefix: '',
    models: ['mistral-large-latest', 'mistral-small-latest', 'codestral-latest'],
  },
  {
    key: 'openrouter',
    label: () => 'OpenRouter',
    url: 'https://openrouter.ai/api/v1',
    prefix: 'sk-or-',
    models: ['openai/gpt-4o', 'anthropic/claude-sonnet-4', 'google/gemini-2.5-pro'],
  },
  {
    key: 'deepseek',
    label: () => 'DeepSeek',
    url: 'https://api.deepseek.com',
    prefix: 'sk-',
    models: ['deepseek-chat', 'deepseek-reasoner'],
  },
  {
    key: 'deepinfra',
    label: () => 'DeepInfra',
    url: 'https://api.deepinfra.com/v1/openai',
    prefix: '',
    models: [
      'deepseek-ai/DeepSeek-V4.1-Flash',
      'deepseek-ai/DeepSeek-V4-Flash-0731',
      'deepseek-ai/DeepSeek-V4-Pro-0813',
      'zai-org/GLM-5.2',
      'zai-org/GLM-5.3-Flash',
    ],
  },
  CUSTOM,
];

type Draft = {
  /// The provider being edited; `null` while adding one.
  slug: string | null;
  kind: string;
  url: string;
  key: string;
  /// Chosen model ids.
  models: string[];
  /// Everything the picker offers: the template catalog plus the provider's own models.
  available: string[];
  customModel: string;
  query: string;
};

function templateFor(kind: string): Template {
  return TEMPLATES.find((template) => template.key === kind) ?? CUSTOM;
}

function hostName(url: string): string {
  try {
    return new URL(url).host || tr('Custom provider');
  } catch {
    return tr('Custom provider');
  }
}

function urlValid(url: string): boolean {
  return /^https?:\/\/\S+\.\S+/.test(url.trim());
}

function keyLooksValid(draft: Draft): boolean {
  const key = draft.key.trim();
  if (key === '') return false;
  const template = templateFor(draft.kind);
  if (template.prefix !== '') {
    return key.startsWith(template.prefix) && key.length >= template.prefix.length + 4;
  }
  return key.length >= (template.custom ? 10 : 12);
}

function messageOf(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause);
}

function newDraft(): Draft {
  return {
    slug: null,
    kind: OPENAI.key,
    url: OPENAI.url,
    key: '',
    models: [],
    available: OPENAI.models.slice(),
    customModel: '',
    query: '',
  };
}

function draftFor(provider: ProviderSummary): Draft {
  const template = templateFor(provider.kind);
  const available = [...template.models, ...provider.models].filter(
    (model, index, all) => all.indexOf(model) === index,
  );
  return {
    slug: provider.slug,
    kind: provider.kind,
    url: provider.url,
    key: '',
    models: provider.models.slice(),
    available,
    customModel: '',
    query: '',
  };
}

export function Providers() {
  const [providers, setProviders] = useState<ProviderSummary[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [draft, setDraft] = useState<Draft | null>(null);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    void reload();
  }, []);

  async function reload(): Promise<void> {
    try {
      setProviders(await listProviders());
      setError(null);
    } catch (cause) {
      setError(messageOf(cause));
    }
  }

  async function save(): Promise<void> {
    if (draft === null) return;
    const name = draft.kind === 'custom' ? hostName(draft.url) : templateFor(draft.kind).label();
    const key = draft.key.trim();
    setBusy(true);
    try {
      if (draft.slug === null) {
        await createProvider({ kind: draft.kind, name, url: draft.url.trim(), key, models: draft.models });
      } else {
        await updateProvider(draft.slug, {
          kind: draft.kind,
          name,
          url: draft.url.trim(),
          models: draft.models,
          ...(key === '' ? {} : { key }),
        });
      }
      setDraft(null);
      setError(null);
      await reload();
    } catch (cause) {
      setError(messageOf(cause));
    } finally {
      setBusy(false);
    }
  }

  async function activate(slug: string): Promise<void> {
    try {
      await activateProvider(slug);
      setError(null);
      await reload();
    } catch (cause) {
      setError(messageOf(cause));
    }
  }

  async function remove(slug: string): Promise<void> {
    try {
      await deleteProvider(slug);
      if (draft?.slug === slug) setDraft(null);
      setError(null);
      await reload();
    } catch (cause) {
      setError(messageOf(cause));
    }
  }

  function changeKind(kind: string): void {
    const template = templateFor(kind);
    setDraft((current) =>
      current === null
        ? null
        : {
            ...current,
            kind,
            url: template.url,
            key: '',
            models: [],
            available: template.models.slice(),
            customModel: '',
          },
    );
  }

  function toggleModel(model: string): void {
    setDraft((current) => {
      if (current === null) return null;
      const chosen = current.models.includes(model)
        ? current.models.filter((known) => known !== model)
        : [...current.models, model];
      return { ...current, models: chosen };
    });
  }

  function selectVisible(models: string[]): void {
    setDraft((current) => {
      if (current === null) return null;
      const chosen = [...current.models];
      for (const model of models) if (!chosen.includes(model)) chosen.push(model);
      return { ...current, models: chosen };
    });
  }

  function addCustomModel(): void {
    setDraft((current) => {
      if (current === null) return null;
      const model = current.customModel.trim();
      if (model === '') return current;
      return {
        ...current,
        models: current.models.includes(model) ? current.models : [...current.models, model],
        available: current.available.includes(model)
          ? current.available
          : [...current.available, model],
        customModel: '',
      };
    });
  }

  return (
    <>
      <p className="admin-kicker">{tr('AI capabilities')}</p>
      <div className="cap-head">
        <h2 className="cap-title">{tr('Providers')}</h2>
        <p className="cap-desc">
          {tr(
            'Connect one or more providers: the API address, the key and the models. pi talks to the provider in use.',
          )}
        </p>
      </div>

      {error !== null && (
        <p className="provider-status is-error" role="alert">
          {error}
        </p>
      )}

      {draft !== null && (
        <div className="provider-editor">
          <div className="settings-row-head">
            <div className="settings-row-title">
              {draft.slug === null ? tr('New provider') : tr('Edit the provider')}
            </div>
          </div>

          <div className="settings-row">
            <div className="settings-row-head">
              <div className="settings-row-title">{tr('API address')}</div>
              <div className="settings-row-desc">
                {tr('Pick a known provider or type your own URL.')}
              </div>
            </div>
            <div className="select-wrap">
              <select
                aria-label={tr('Provider')}
                value={draft.kind}
                onChange={(event) => changeKind(event.target.value)}
              >
                {TEMPLATES.map((template) => (
                  <option key={template.key} value={template.key}>
                    {template.label()}
                  </option>
                ))}
              </select>
              <span className="select-chevron" aria-hidden="true">
                <ChevronDownIcon />
              </span>
            </div>
            {(draft.kind === 'custom' || draft.slug !== null) && (
              <label className="field">
                <span className="field-prefix">URL</span>
                <input
                  type="url"
                  value={draft.url}
                  placeholder="https://api.example.com/v1"
                  autoComplete="off"
                  spellCheck={false}
                  onChange={(event) =>
                    setDraft((current) =>
                      current === null ? null : { ...current, url: event.target.value },
                    )
                  }
                />
              </label>
            )}
          </div>

          <div className="settings-row">
            <div className="settings-row-head">
              <div className="settings-row-title">{tr('API key')}</div>
              <div className="settings-row-desc">
                {draft.slug === null
                  ? tr('The key is stored sealed in the database.')
                  : tr('The key is stored: type a new one to replace it.')}
              </div>
            </div>
            <label className="field">
              <input
                type="password"
                value={draft.key}
                placeholder={tr('Paste the key')}
                autoComplete="off"
                spellCheck={false}
                onChange={(event) =>
                  setDraft((current) =>
                    current === null ? null : { ...current, key: event.target.value },
                  )
                }
              />
            </label>
          </div>

          <div className="settings-row">
            <div className="settings-row-head">
              <div className="settings-row-title">{tr('Models')}</div>
              <div className="settings-row-desc">{tr('Choose the models pi may use.')}</div>
            </div>
            <ModelPicker
              draft={draft}
              onChange={(changes) =>
                setDraft((current) => (current === null ? null : { ...current, ...changes }))
              }
              onToggle={toggleModel}
              onSelectAll={selectVisible}
              onClear={() => setDraft((current) => (current === null ? null : { ...current, models: [] }))}
              onAddCustom={addCustomModel}
            />
          </div>

          <p
            className={`provider-status${
              draft.key.trim() !== '' && !keyLooksValid(draft) ? ' is-error' : ''
            }`}
          >
            {statusOf(draft)}
          </p>

          <div className="provider-actions">
            <button
              className="btn-primary"
              type="button"
              disabled={busy || !canSave(draft)}
              onClick={() => void save()}
            >
              {tr('Save')}
            </button>
            <button className="btn-ghost" type="button" onClick={() => setDraft(null)}>
              {tr('Cancel')}
            </button>
          </div>
        </div>
      )}

      <div className="providers-block">
        <div className="settings-row-head">
          <div className="settings-row-title">{tr('Connected providers')}</div>
        </div>
        {providers === null ? null : providers.length === 0 ? (
          <div className="provider-empty">{tr('No providers yet.')}</div>
        ) : (
          <div className="member-list">
            {providers.map((provider) => (
              <div className="member-row provider-row" key={provider.slug}>
                <button
                  className="member-row-link provider-row-link"
                  type="button"
                  aria-label={tr('Edit {name}', { name: provider.name })}
                  onClick={() => setDraft(draftFor(provider))}
                >
                  <span className="provider-info">
                    <span className="provider-name">
                      {provider.name}
                      {provider.active && (
                        <span className="provider-badge">{tr('in use')}</span>
                      )}
                    </span>
                    <span className="provider-meta">
                      {(provider.models.length === 0
                        ? tr('no models')
                        : provider.models.join(', ')) +
                        ' · ' +
                        (provider.keyHint === null
                          ? tr('no key')
                          : `•••• ${provider.keyHint}`)}
                    </span>
                  </span>
                </button>
                {!provider.active && (
                  <button
                    className="member-remove"
                    type="button"
                    aria-label={tr('Use {name} for chats', { name: provider.name })}
                    onClick={() => void activate(provider.slug)}
                  >
                    <CheckIcon />
                  </button>
                )}
                <button
                  className="member-remove"
                  type="button"
                  aria-label={tr('Delete {name}', { name: provider.name })}
                  onClick={() => void remove(provider.slug)}
                >
                  <XIcon />
                </button>
              </div>
            ))}
          </div>
        )}
        {draft === null && (
          <button className="provider-add" type="button" onClick={() => setDraft(newDraft())}>
            <PlusIcon />
            <span>{tr('Add provider')}</span>
          </button>
        )}
      </div>
    </>
  );
}

function canSave(draft: Draft): boolean {
  if (!urlValid(draft.url) || draft.models.length === 0) return false;
  if (draft.key.trim() !== '') return keyLooksValid(draft);
  return draft.slug !== null;
}

function statusOf(draft: Draft): string {
  if (!urlValid(draft.url)) return tr('Set the API address.');
  if (draft.models.length === 0) return tr('Choose at least one model.');
  if (draft.key.trim() !== '' && !keyLooksValid(draft)) {
    return tr('The key does not look right: check it.');
  }
  if (draft.key.trim() === '' && draft.slug === null) return tr('Paste the key to store it.');
  return tr('Ready to save.');
}

function ModelPicker({
  draft,
  onChange,
  onToggle,
  onSelectAll,
  onClear,
  onAddCustom,
}: {
  draft: Draft;
  onChange: (changes: Partial<Draft>) => void;
  onToggle: (model: string) => void;
  onSelectAll: (models: string[]) => void;
  onClear: () => void;
  onAddCustom: () => void;
}) {
  const query = draft.query.trim().toLowerCase();
  const visible = draft.available.filter(
    (model) => query === '' || model.toLowerCase().includes(query),
  );

  return (
    <div className="model-picker">
      <div className="model-search">
        <span className="combo-search-icon" aria-hidden="true">
          <SearchIcon />
        </span>
        <input
          className="model-search-input"
          type="text"
          value={draft.query}
          placeholder={tr('Search a model…')}
          autoComplete="off"
          spellCheck={false}
          onChange={(event) => onChange({ query: event.target.value })}
        />
      </div>
      <div className="model-bar">
        <span className="model-count">
          {draft.models.length === 0
            ? tr('No models chosen')
            : trn('{count} model', '{count} models', draft.models.length, {
                count: draft.models.length,
              })}
        </span>
        <div className="model-bulk">
          <button
            className="model-bulk-btn"
            type="button"
            disabled={visible.length === 0}
            onClick={() => onSelectAll(visible)}
          >
            {tr('Select all')}
          </button>
          <button
            className="model-bulk-btn"
            type="button"
            disabled={draft.models.length === 0}
            onClick={onClear}
          >
            {tr('Clear')}
          </button>
        </div>
      </div>
      <div className={`model-list${visible.length === 0 ? ' is-empty' : ''}`}>
        {visible.length === 0 ? (
          <div className="model-empty">
            {draft.available.length === 0 ? tr('No models for this provider yet.') : tr('Nothing found.')}
          </div>
        ) : (
          visible.map((model) => {
            const chosen = draft.models.includes(model);
            return (
              <button
                className={`model-option${chosen ? ' is-selected' : ''}`}
                type="button"
                role="checkbox"
                aria-checked={chosen}
                key={model}
                onClick={() => onToggle(model)}
              >
                <span className="model-check" aria-hidden="true">
                  {chosen && <CheckIcon />}
                </span>
                <span className="model-name">{model}</span>
              </button>
            );
          })
        )}
      </div>
      {draft.kind === 'custom' && (
        <div className="model-add">
          <label className="field">
            <span className="field-prefix">ID</span>
            <input
              type="text"
              value={draft.customModel}
              placeholder={tr('model id, like llama-3.1-70b')}
              autoComplete="off"
              spellCheck={false}
              onChange={(event) => onChange({ customModel: event.target.value })}
            />
          </label>
          <button
            className="btn-ghost"
            type="button"
            disabled={draft.customModel.trim() === ''}
            onClick={onAddCustom}
          >
            {tr('Add')}
          </button>
        </div>
      )}
    </div>
  );
}
