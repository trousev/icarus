// The profile screen: the person, their avatar and the settings that become functional later.

import {
  useEffect,
  useId,
  useRef,
  useState,
  type KeyboardEvent as ReactKeyboardEvent,
} from 'react';
import { CheckIcon, ChevronDownIcon, PencilIcon, ShieldIcon, XIcon } from './Icons';
import { t, type MessageKey } from './i18n';
import type { Profile } from './api';

export type SettingsSection = 'personal' | 'security';

const LANGUAGES: { value: string; key: MessageKey }[] = [
  { value: 'ru', key: 'lang.ru' },
  { value: 'en', key: 'lang.en' },
];

const ROLE_KEYS: Record<string, MessageKey> = {
  guest: 'admin.roleGuest',
  user: 'admin.roleUser',
  admin: 'admin.roleAdmin',
};

type SettingsProps = {
  profile: Profile | null;
  section: SettingsSection;
  onAvatarChange: (file: File) => Promise<void>;
  onAvatarClear: () => Promise<void>;
};

export function Settings({ profile, section, onAvatarChange, onAvatarClear }: SettingsProps) {
  if (section === 'security') {
    return (
      <>
        <p className="admin-kicker">{t('settings.security')}</p>
        <div className="settings-empty">
          <div className="settings-empty-icon" aria-hidden="true">
            <ShieldIcon />
          </div>
          <h2 className="settings-empty-title">{t('settings.securitySoonTitle')}</h2>
          <p className="settings-empty-text">{t('settings.securityEmpty')}</p>
        </div>
      </>
    );
  }

  return (
    <>
      <p className="admin-kicker">{t('settings.personal')}</p>
      {profile !== null && (
        <UserPanel
          profile={profile}
          onAvatarChange={onAvatarChange}
          onAvatarClear={onAvatarClear}
        />
      )}
    </>
  );
}

function UserPanel({
  profile,
  onAvatarChange,
  onAvatarClear,
}: {
  profile: Profile;
  onAvatarChange: (file: File) => Promise<void>;
  onAvatarClear: () => Promise<void>;
}) {
  const [telegram, setTelegram] = useState(profile.telegram ?? '');
  const [botLanguage, setBotLanguage] = useState(profile.botLanguage);
  const [uiLanguage, setUiLanguage] = useState(profile.uiLanguage);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const fileRef = useRef<HTMLInputElement>(null);

  async function changeAvatar(file: File) {
    setError(null);
    setBusy(true);
    try {
      await onAvatarChange(file);
    } catch (cause) {
      setError(t('settings.avatarFailed', { message: messageOf(cause) }));
    } finally {
      setBusy(false);
    }
  }

  async function clearAvatar() {
    setError(null);
    setBusy(true);
    try {
      await onAvatarClear();
    } catch (cause) {
      setError(t('settings.avatarFailed', { message: messageOf(cause) }));
    } finally {
      setBusy(false);
    }
  }

  const meta = [
    profile.login,
    t(ROLE_KEYS[profile.role] ?? 'admin.roleGuest'),
    telegram === '' ? '' : `@${telegram}`,
  ]
    .filter((part) => part !== '')
    .join(' · ');

  return (
    <>
      <header className="admin-head">
        <div className="avatar-editor">
          <input
            ref={fileRef}
            type="file"
            accept="image/*"
            hidden
            onChange={(event) => {
              const file = event.target.files?.[0];
              event.target.value = '';
              if (file !== undefined) void changeAvatar(file);
            }}
          />
          <button
            className="admin-avatar-lg avatar-editable"
            type="button"
            aria-label={t('settings.avatarChange')}
            title={t('settings.avatarChange')}
            aria-busy={busy}
            onClick={() => fileRef.current?.click()}
          >
            {profile.avatarUrl === null ? (
              initials(profile.displayName)
            ) : (
              <img src={profile.avatarUrl} alt="" />
            )}
            <span className="avatar-edit-overlay" aria-hidden="true">
              <PencilIcon />
            </span>
          </button>
          {profile.avatarUrl !== null && (
            <button
              className="avatar-clear"
              type="button"
              aria-label={t('settings.avatarRemove')}
              title={t('settings.avatarRemove')}
              onClick={() => void clearAvatar()}
            >
              <XIcon />
            </button>
          )}
        </div>
        <div className="admin-head-text">
          <h1>{profile.displayName}</h1>
          <p className="admin-head-meta">{meta}</p>
        </div>
      </header>

      {error !== null && (
        <p className="settings-hint" role="status">
          {error}
        </p>
      )}

      <section className="admin-block">
        <h2 className="admin-label">{t('settings.user')}</h2>
        <div className="settings-list">
          <div className="settings-row">
            <div className="settings-row-head">
              <div className="settings-row-title">{t('settings.login')}</div>
              <div className="settings-row-desc">{t('settings.loginHint')}</div>
            </div>
            <div className="field is-readonly">
              <input
                type="text"
                value={profile.login}
                readOnly
                tabIndex={-1}
                aria-label={t('settings.login')}
              />
            </div>
          </div>

          <div className="settings-row">
            <div className="settings-row-head">
              <div className="settings-row-title">{t('settings.telegram')}</div>
              <div className="settings-row-desc">{t('settings.telegramHint')}</div>
            </div>
            <div className="field">
              <span className="field-prefix">@</span>
              <input
                type="text"
                value={telegram}
                placeholder="username"
                autoComplete="off"
                spellCheck={false}
                aria-label={t('settings.telegramLabel')}
                onChange={(event) =>
                  setTelegram(event.target.value.replace(/^@+/, '').replace(/\s+/g, ''))
                }
              />
            </div>
          </div>

          <div className="settings-row">
            <div className="settings-row-head">
              <div className="settings-row-title">{t('settings.botLanguage')}</div>
              <div className="settings-row-desc">{t('settings.botLanguageHint')}</div>
            </div>
            <LanguageCombo
              value={botLanguage}
              label={t('settings.botLanguage')}
              onChange={setBotLanguage}
            />
          </div>

          <div className="settings-row">
            <div className="settings-row-head">
              <div className="settings-row-title">{t('settings.uiLanguage')}</div>
              <div className="settings-row-desc">{t('settings.uiLanguageHint')}</div>
            </div>
            <LanguageCombo
              value={uiLanguage}
              label={t('settings.uiLanguage')}
              onChange={setUiLanguage}
            />
          </div>
        </div>
      </section>
    </>
  );
}

function LanguageCombo({
  value,
  label,
  onChange,
}: {
  value: string;
  label: string;
  onChange: (value: string) => void;
}) {
  const [open, setOpen] = useState(false);
  const [active, setActive] = useState(-1);
  const rootRef = useRef<HTMLDivElement>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const listId = useId();

  useEffect(() => {
    if (!open) return;
    const onMouseDown = (event: MouseEvent) => {
      if (rootRef.current?.contains(event.target as Node) === true) return;
      setOpen(false);
    };
    document.addEventListener('mousedown', onMouseDown);
    return () => document.removeEventListener('mousedown', onMouseDown);
  }, [open]);

  function show() {
    setActive(LANGUAGES.findIndex((language) => language.value === value));
    setOpen(true);
  }

  function close(focus: boolean) {
    setOpen(false);
    if (focus) triggerRef.current?.focus();
  }

  function choose(index: number) {
    const language = LANGUAGES[index];
    if (language === undefined) return;
    onChange(language.value);
    close(true);
  }

  function onKeyDown(event: ReactKeyboardEvent<HTMLButtonElement>) {
    if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      event.preventDefault();
      if (!open) {
        show();
        return;
      }
      setActive((previous) =>
        event.key === 'ArrowDown'
          ? Math.min(previous + 1, LANGUAGES.length - 1)
          : Math.max(previous - 1, 0),
      );
    } else if (event.key === 'Enter' || event.key === ' ') {
      event.preventDefault();
      if (!open) {
        show();
        return;
      }
      choose(active < 0 ? 0 : active);
    } else if (event.key === 'Escape') {
      if (!open) return;
      event.preventDefault();
      event.stopPropagation();
      close(true);
    } else if (event.key === 'Tab' && open) {
      close(false);
    }
  }

  return (
    <div className={`combo lang-combo${open ? ' is-open' : ''}`} ref={rootRef}>
      <button
        ref={triggerRef}
        className="combo-control combo-trigger"
        type="button"
        aria-haspopup="listbox"
        aria-expanded={open}
        aria-controls={listId}
        aria-label={label}
        aria-activedescendant={open && active >= 0 ? `${listId}-${active}` : undefined}
        onClick={() => (open ? close(true) : show())}
        onKeyDown={onKeyDown}
      >
        <span className="combo-value">{labelFor(value)}</span>
        <span className="combo-chevron" aria-hidden="true">
          <ChevronDownIcon />
        </span>
      </button>
      {open && (
        <div className="combo-menu" id={listId} role="listbox">
          {LANGUAGES.map((language, index) => {
            const selected = language.value === value;
            return (
              <button
                key={language.value}
                id={`${listId}-${index}`}
                className={`combo-option${selected ? ' is-selected' : ''}${
                  index === active ? ' is-active' : ''
                }`}
                type="button"
                role="option"
                aria-selected={selected}
                onMouseDown={(event) => event.preventDefault()}
                onClick={() => choose(index)}
              >
                <span className="combo-option-text">
                  <span className="combo-option-name">{t(language.key)}</span>
                  <span className="combo-option-sub">{language.value.toUpperCase()}</span>
                </span>
                <span className="combo-check" aria-hidden="true">
                  <CheckIcon />
                </span>
              </button>
            );
          })}
        </div>
      )}
    </div>
  );
}

function labelFor(value: string): string {
  const language = LANGUAGES.find((item) => item.value === value) ?? LANGUAGES[0];
  return language === undefined ? value : t(language.key);
}

function initials(name: string): string {
  const parts = name.trim().split(/\s+/);
  const letters = (parts[0]?.charAt(0) ?? '') + (parts[1]?.charAt(0) ?? '');
  return letters.toUpperCase() || '?';
}

function messageOf(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause);
}
