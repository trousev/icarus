// The profile screen: the person, their avatar and the settings that become functional later.

import {
  useEffect,
  useId,
  useRef,
  useState,
  type KeyboardEvent as ReactKeyboardEvent,
} from 'react';
import { CheckIcon, ChevronDownIcon, PencilIcon, ShieldIcon, XIcon } from './Icons';
import { LANGUAGES, tr } from './i18n';
import type { Profile } from './api';

export type SettingsSection = 'personal' | 'security';

type SettingsProps = {
  profile: Profile | null;
  section: SettingsSection;
  onAvatarChange: (file: File) => Promise<void>;
  onAvatarClear: () => Promise<void>;
  onUiLanguageChange: (language: string) => Promise<void>;
};

export function Settings({
  profile,
  section,
  onAvatarChange,
  onAvatarClear,
  onUiLanguageChange,
}: SettingsProps) {
  if (section === 'security') {
    return (
      <>
        <p className="admin-kicker">{tr('Security')}</p>
        <div className="settings-empty">
          <div className="settings-empty-icon" aria-hidden="true">
            <ShieldIcon />
          </div>
          <h2 className="settings-empty-title">{tr('Coming soon')}</h2>
          <p className="settings-empty-text">{tr('Security settings will appear here: sign-in, sessions and access control.')}</p>
        </div>
      </>
    );
  }

  return (
    <>
      <p className="admin-kicker">{tr('Personal settings')}</p>
      {profile !== null && (
        <UserPanel
          profile={profile}
          onAvatarChange={onAvatarChange}
          onAvatarClear={onAvatarClear}
          onUiLanguageChange={onUiLanguageChange}
        />
      )}
    </>
  );
}

function UserPanel({
  profile,
  onAvatarChange,
  onAvatarClear,
  onUiLanguageChange,
}: {
  profile: Profile;
  onAvatarChange: (file: File) => Promise<void>;
  onAvatarClear: () => Promise<void>;
  onUiLanguageChange: (language: string) => Promise<void>;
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
      setError(tr('Could not change the avatar: {message}', { message: messageOf(cause) }));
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
      setError(tr('Could not change the avatar: {message}', { message: messageOf(cause) }));
    } finally {
      setBusy(false);
    }
  }

  async function changeLanguage(value: string) {
    const previous = uiLanguage;
    setUiLanguage(value);
    setError(null);
    try {
      await onUiLanguageChange(value);
    } catch (cause) {
      setUiLanguage(previous);
      setError(tr('Could not change the language: {message}', { message: messageOf(cause) }));
    }
  }

  const meta = [
    profile.login,
    roleLabel(profile.role),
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
            aria-label={tr('Change avatar')}
            title={tr('Change avatar')}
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
              aria-label={tr('Remove avatar')}
              title={tr('Remove avatar')}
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
        <h2 className="admin-label">{tr('User settings')}</h2>
        <div className="settings-list">
          <div className="settings-row">
            <div className="settings-row-head">
              <div className="settings-row-title">{tr('System login')}</div>
              <div className="settings-row-desc">{tr('Provided by the system and cannot be changed.')}</div>
            </div>
            <div className="field is-readonly">
              <input
                type="text"
                value={profile.login}
                readOnly
                tabIndex={-1}
                aria-label={tr('System login')}
              />
            </div>
          </div>

          <div className="settings-row">
            <div className="settings-row-head">
              <div className="settings-row-title">{tr('Telegram')}</div>
              <div className="settings-row-desc">{tr('The account the bot access is linked to.')}</div>
            </div>
            <div className="field">
              <span className="field-prefix">@</span>
              <input
                type="text"
                value={telegram}
                placeholder="username"
                autoComplete="off"
                spellCheck={false}
                aria-label={tr('Telegram username')}
                onChange={(event) =>
                  setTelegram(event.target.value.replace(/^@+/, '').replace(/\s+/g, ''))
                }
              />
            </div>
          </div>

          <div className="settings-row">
            <div className="settings-row-head">
              <div className="settings-row-title">{tr('Bot reply language')}</div>
              <div className="settings-row-desc">{tr('The language the bot answers this person in.')}</div>
            </div>
            <LanguageCombo
              value={botLanguage}
              label={tr('Bot reply language')}
              onChange={setBotLanguage}
            />
          </div>

          <div className="settings-row">
            <div className="settings-row-head">
              <div className="settings-row-title">{tr('Interface language')}</div>
              <div className="settings-row-desc">{tr('The Icarus interface language for this person.')}</div>
            </div>
            <LanguageCombo
              value={uiLanguage}
              label={tr('Interface language')}
              onChange={(value) => void changeLanguage(value)}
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
    setActive(LANGUAGES.findIndex((language) => language === value));
    setOpen(true);
  }

  function close(focus: boolean) {
    setOpen(false);
    if (focus) triggerRef.current?.focus();
  }

  function choose(index: number) {
    const language = LANGUAGES[index];
    if (language === undefined) return;
    onChange(language);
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
            const selected = language === value;
            return (
              <button
                key={language}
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
                  <span className="combo-option-name">{languageName(language)}</span>
                  <span className="combo-option-sub">{language.toUpperCase()}</span>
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
  return LANGUAGES.some((language) => language === value) ? languageName(value) : value.toUpperCase();
}

/// The language's own name: `ru` is shown in Russian, not as the English word.
function languageName(value: string): string {
  const name = new Intl.DisplayNames([value], { type: 'language' }).of(value);
  if (name === undefined) return value;
  return name.charAt(0).toUpperCase() + name.slice(1);
}

function roleLabel(role: string): string {
  if (role === 'admin') return tr('Administrator');
  if (role === 'user') return tr('User');
  return tr('Guest');
}

function initials(name: string): string {
  const parts = name.trim().split(/\s+/);
  const letters = (parts[0]?.charAt(0) ?? '') + (parts[1]?.charAt(0) ?? '');
  return letters.toUpperCase() || '?';
}

function messageOf(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause);
}
