// The admin screen: people known to the service and the groups they belong to.
//
// `useAdmin` owns the data, so the sidebar list and the detail pane stay in sync while they live on
// opposite sides of the layout.

import { useState, type FormEvent, type MouseEvent as ReactMouseEvent } from 'react';
import { createPortal } from 'react-dom';
import {
  ChevronDownIcon,
  DotsIcon,
  PencilIcon,
  PlusIcon,
  SearchIcon,
  TrashIcon,
  UsersIcon,
  XIcon,
} from './Icons';
import { SectionHeader } from './SectionHeader';
import { tr, trn } from './i18n';
import type { GroupSummary, UserSummary } from './api';
import type { AdminController, AdminSelection } from './useAdmin';

const ACCESS_LEVELS = ['guest', 'user', 'admin'] as const;

function matches(haystack: string[], query: string): boolean {
  if (query === '') return true;
  return haystack.join(' ').toLowerCase().includes(query);
}

export function AdminNav({
  admin,
  role,
  onNavigate,
}: {
  admin: AdminController;
  role: string;
  onNavigate: () => void;
}) {
  const isAdmin = role === 'admin';
  const [usersCollapsed, setUsersCollapsed] = useState(false);
  const [groupsCollapsed, setGroupsCollapsed] = useState(false);
  const [name, setName] = useState('');
  const [menu, setMenu] = useState<{
    groupId: string;
    right: number;
    top: number;
    bottom: number;
  } | null>(null);
  const [renaming, setRenaming] = useState(false);
  const [renameValue, setRenameValue] = useState('');

  const query = admin.query.trim().toLowerCase();
  const users = admin.users.filter((user) =>
    matches([user.displayName, user.externalId, roleLabel(user.role)], query),
  );
  const groups = admin.groups.filter((group) => matches([group.name], query));
  const menuGroup =
    menu === null ? undefined : admin.groups.find((group) => group.id === menu.groupId);

  function select(selection: AdminSelection) {
    admin.select(selection);
    onNavigate();
  }

  function toggleSection(toggle: () => void) {
    if (query !== '') {
      admin.setQuery('');
      return;
    }
    toggle();
  }

  function openMenu(event: ReactMouseEvent<HTMLButtonElement>, group: GroupSummary) {
    event.stopPropagation();
    if (menu?.groupId === group.id) {
      setMenu(null);
      return;
    }
    const rect = event.currentTarget.getBoundingClientRect();
    setMenu({
      groupId: group.id,
      right: Math.max(8, window.innerWidth - rect.right),
      top: rect.bottom + 6,
      bottom: window.innerHeight - rect.top + 6,
    });
    setRenaming(false);
  }

  function closeMenu() {
    setMenu(null);
    setRenaming(false);
  }

  function submitGroup(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const clean = name.trim();
    if (clean === '') return;
    setName('');
    void admin.createGroup(clean);
  }

  function submitRename(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (menuGroup === undefined) return;
    const clean = renameValue.trim();
    if (clean === '') return;
    closeMenu();
    void admin.renameGroup(menuGroup.id, clean);
  }

  return (
    <>
      <div className="admin-search">
        <span className="admin-search-icon" aria-hidden="true">
          <SearchIcon />
        </span>
        <input
          type="search"
          value={admin.query}
          placeholder={tr('Search users and groups')}
          aria-label={tr('Search users and groups')}
          autoComplete="off"
          spellCheck={false}
          onChange={(event) => admin.setQuery(event.target.value)}
        />
        {admin.query !== '' && (
          <button
            className="admin-search-clear"
            type="button"
            aria-label={tr('Clear search')}
            onClick={() => admin.setQuery('')}
          >
            <XIcon />
          </button>
        )}
      </div>

      <nav className="chat-nav admin-nav" aria-label={tr('Users and groups')}>
        <SectionHeader
          label={tr('Users')}
          collapsed={query === '' && usersCollapsed}
          onToggle={() => toggleSection(() => setUsersCollapsed((value) => !value))}
        />
        {(query !== '' || !usersCollapsed) &&
          (users.length === 0 ? (
            <div className="folder-empty">
              {query === '' ? tr('No users yet') : tr('No users found')}
            </div>
          ) : (
            users.map((user) => (
              <button
                className={`admin-row${
                  admin.selection?.type === 'user' && admin.selection.id === user.id
                    ? ' active'
                    : ''
                }`}
                type="button"
                key={user.id}
                aria-current={
                  admin.selection?.type === 'user' && admin.selection.id === user.id
                    ? 'true'
                    : undefined
                }
                onClick={() => select({ type: 'user', id: user.id })}
              >
                <span className="admin-avatar" aria-hidden="true">
                  {initials(user.displayName)}
                </span>
                <span className="admin-row-text">
                  <span className="admin-row-name">{user.displayName}</span>
                  <span className="admin-row-sub">{userSub(user)}</span>
                </span>
              </button>
            ))
          ))}

        <SectionHeader
          label={tr('Groups')}
          collapsed={query === '' && groupsCollapsed}
          onToggle={() => toggleSection(() => setGroupsCollapsed((value) => !value))}
        />
        {(query !== '' || !groupsCollapsed) && (
          <>
            {query === '' &&
              isAdmin &&
              (admin.creatingGroup ? (
                <form className="admin-group-create" onSubmit={submitGroup}>
                  <input
                    type="text"
                    value={name}
                    placeholder={tr('Group name')}
                    aria-label={tr('New group name')}
                    maxLength={60}
                    autoFocus
                    onChange={(event) => setName(event.target.value)}
                    onKeyDown={(event) => {
                      if (event.key !== 'Escape') return;
                      event.stopPropagation();
                      setName('');
                      admin.cancelCreateGroup();
                    }}
                  />
                  <button type="submit">{tr('Create')}</button>
                </form>
              ) : (
                <button
                  className="admin-add-group"
                  type="button"
                  onClick={admin.beginCreateGroup}
                >
                  <PlusIcon />
                  <span>{tr('Add a group')}</span>
                </button>
              ))}
            {groups.length === 0 ? (
              <div className="folder-empty">
                {query === '' ? tr('No groups yet') : tr('No groups found')}
              </div>
            ) : (
              groups.map((group) => (
                <div
                  className={`admin-row-wrap${menu?.groupId === group.id ? ' menu-open' : ''}`}
                  key={group.id}
                >
                  <button
                    className={`admin-row${
                      admin.selection?.type === 'group' && admin.selection.id === group.id
                        ? ' active'
                        : ''
                    }`}
                    type="button"
                    aria-current={
                      admin.selection?.type === 'group' && admin.selection.id === group.id
                        ? 'true'
                        : undefined
                    }
                    onClick={() => select({ type: 'group', id: group.id })}
                  >
                    <span className="admin-avatar is-group" aria-hidden="true">
                      <UsersIcon />
                    </span>
                    <span className="admin-row-text">
                      <span className="admin-row-name">{group.name}</span>
                      <span className="admin-row-sub">
                        {trn('{count} member', '{count} members', group.memberIds.length)}
                      </span>
                    </span>
                  </button>
                  {isAdmin && (
                    <button
                      className="admin-more"
                      type="button"
                      aria-label={tr('Group actions: {name}', { name: group.name })}
                      aria-haspopup="menu"
                      aria-expanded={menu?.groupId === group.id}
                      onClick={(event) => openMenu(event, group)}
                    >
                      <DotsIcon />
                    </button>
                  )}
                </div>
              ))
            )}
          </>
        )}
      </nav>

      {/* The menu is fixed and lives above the sidebar: outside its stacking context on mobile. */}
      {isAdmin &&
        menu !== null &&
        menuGroup !== undefined &&
        createPortal(
          <>
            <div className="chat-menu-scrim" onClick={closeMenu} />
            <div
              className="chat-menu"
              role="menu"
              aria-label={tr('Group actions: {name}', { name: menuGroup.name })}
              style={{
                right: menu.right,
                ...(menu.bottom < menu.top ? { bottom: menu.bottom } : { top: menu.top }),
              }}
            >
              {renaming ? (
                <form className="chat-rename" onSubmit={submitRename}>
                  <input
                    type="text"
                    value={renameValue}
                    maxLength={60}
                    aria-label={tr('New name')}
                    autoFocus
                    onChange={(event) => setRenameValue(event.target.value)}
                  />
                  <button type="submit">{tr('Save')}</button>
                </form>
              ) : (
                <>
                  <button
                    className="chat-menu-item"
                    type="button"
                    role="menuitem"
                    onClick={() => {
                      setRenameValue(menuGroup.name);
                      setRenaming(true);
                    }}
                  >
                    <PencilIcon />
                    <span className="chat-menu-label">{tr('Rename')}</span>
                  </button>
                  <button
                    className="chat-menu-item"
                    type="button"
                    role="menuitem"
                    onClick={() => {
                      const id = menuGroup.id;
                      closeMenu();
                      void admin.deleteGroup(id);
                    }}
                  >
                    <TrashIcon />
                    <span className="chat-menu-label">{tr('Delete group')}</span>
                  </button>
                </>
              )}
            </div>
          </>,
          document.body,
        )}
    </>
  );
}

export function AdminDetail({
  admin,
  role,
}: {
  admin: AdminController;
  role: string;
}) {
  const isAdmin = role === 'admin';
  const selected = admin.selection;
  const user =
    selected?.type === 'user'
      ? admin.users.find((item) => item.id === selected.id)
      : undefined;
  const group =
    selected?.type === 'group'
      ? admin.groups.find((item) => item.id === selected.id)
      : undefined;

  return (
    <div className="admin" id="adminView">
      <div className="admin-inner">
        <p className="admin-kicker">{tr('Users and groups')}</p>
        {admin.error !== null && (
          <p className="admin-error" role="alert">
            {admin.error}
          </p>
        )}
        {group !== undefined ? (
          <GroupPanel admin={admin} group={group} canManage={isAdmin} />
        ) : user !== undefined ? (
          <UserPanel admin={admin} user={user} isAdmin={isAdmin} />
        ) : (
          <p className="admin-empty">{tr('Select a user or a group.')}</p>
        )}
      </div>
    </div>
  );
}

function GroupPanel({
  admin,
  group,
  canManage,
}: {
  admin: AdminController;
  group: GroupSummary;
  canManage: boolean;
}) {
  const members = group.memberIds
    .map((id) => admin.users.find((user) => user.id === id))
    .filter((user): user is UserSummary => user !== undefined);
  const candidates = admin.users.filter((user) => !group.memberIds.includes(user.id));

  return (
    <>
      <header className="admin-head">
        <span className="admin-avatar-lg is-group" aria-hidden="true">
          <UsersIcon />
        </span>
        <div className="admin-head-text">
          <h1>{group.name}</h1>
          <p className="admin-head-meta">
            {trn('{count} member', '{count} members', members.length)}
          </p>
        </div>
      </header>

      <section className="admin-block">
        <h2 className="admin-label">{tr('Members')}</h2>
        <div className="member-list">
          {members.length === 0 ? (
            <div className="member-empty">{tr('No members in the group yet.')}</div>
          ) : (
            members.map((member) => (
              <div className="member-row" key={member.id}>
                <span className="admin-avatar" aria-hidden="true">
                  {initials(member.displayName)}
                </span>
                <span className="admin-row-text">
                  <span className="admin-row-name">{member.displayName}</span>
                  <span className="admin-row-sub">{userSub(member)}</span>
                </span>
                {canManage && (
                  <button
                    className="member-remove"
                    type="button"
                    aria-label={tr('Remove {name} from the group', { name: member.displayName })}
                    onClick={() => void admin.removeMember(group.id, member.id)}
                  >
                    <XIcon />
                  </button>
                )}
              </div>
            ))
          )}
        </div>
        {canManage && candidates.length > 0 && (
          <div className="member-add">
            <label className="member-add-label" htmlFor="memberPicker">
              {tr('Add a member')}
            </label>
            <UserPicker
              id="memberPicker"
              users={candidates}
              onPick={(userId) => void admin.addMember(group.id, userId)}
            />
          </div>
        )}
      </section>
    </>
  );
}

function UserPanel({
  admin,
  user,
  isAdmin,
}: {
  admin: AdminController;
  user: UserSummary;
  isAdmin: boolean;
}) {
  const groups = admin.groups.filter((group) => group.memberIds.includes(user.id));

  return (
    <>
      <header className="admin-head">
        <span className="admin-avatar-lg" aria-hidden="true">
          {initials(user.displayName)}
        </span>
        <div className="admin-head-text">
          <h1>{user.displayName}</h1>
          <p className="admin-head-meta">{userSub(user)}</p>
        </div>
        {isAdmin && (
          <button
            className="admin-impersonate"
            type="button"
            onClick={() => void admin.impersonate(user.id)}
          >
            {tr('Impersonate')}
          </button>
        )}
      </header>

      {isAdmin && (
        <section className="admin-block">
          <h2 className="admin-label">{tr('Access level')}</h2>
          <p className="admin-hint">{tr('Controls what the user can do in Icarus.')}</p>
          <div className="segmented" role="group" aria-label={tr('Access level')}>
            {ACCESS_LEVELS.map((level) => {
              const on = user.role === level;
              return (
                <button
                  className={`segmented-btn${on ? ' is-on' : ''}`}
                  type="button"
                  key={level}
                  aria-pressed={on}
                  onClick={() => {
                    if (!on) void admin.setRole(user.id, level);
                  }}
                >
                  {roleLabel(level)}
                </button>
              );
            })}
          </div>
        </section>
      )}

      <section className="admin-block">
        <h2 className="admin-label">{tr('Groups')}</h2>
        <div className="member-list">
          {groups.length === 0 ? (
            <div className="member-empty">{tr('Not in any groups.')}</div>
          ) : (
            groups.map((group) => (
              <button
                className="member-row member-row-link"
                type="button"
                key={group.id}
                onClick={() => admin.select({ type: 'group', id: group.id })}
              >
                <span className="admin-avatar is-group" aria-hidden="true">
                  <UsersIcon />
                </span>
                <span className="admin-row-text">
                  <span className="admin-row-name">{group.name}</span>
                  <span className="admin-row-sub">
                    {trn('{count} member', '{count} members', group.memberIds.length)}
                  </span>
                </span>
              </button>
            ))
          )}
        </div>
      </section>
    </>
  );
}

function UserPicker({
  id,
  users,
  onPick,
}: {
  id: string;
  users: UserSummary[];
  onPick: (userId: string) => void;
}) {
  const [query, setQuery] = useState('');
  const [open, setOpen] = useState(false);
  const found = users.filter((user) =>
    matches([user.displayName, user.externalId], query.trim().toLowerCase()),
  );

  return (
    <div className={`combo${open ? ' is-open' : ''}`}>
      <div className="combo-control">
        <span className="combo-search-icon" aria-hidden="true">
          <SearchIcon />
        </span>
        <input
          className="combo-input"
          id={id}
          type="text"
          role="combobox"
          aria-expanded={open}
          aria-autocomplete="list"
          placeholder={tr('Find a user…')}
          autoComplete="off"
          spellCheck={false}
          value={query}
          onFocus={() => setOpen(true)}
          onBlur={() => setOpen(false)}
          onChange={(event) => {
            setQuery(event.target.value);
            setOpen(true);
          }}
          onKeyDown={(event) => {
            if (event.key === 'Escape') setOpen(false);
          }}
        />
        <span className="combo-chevron" aria-hidden="true">
          <ChevronDownIcon />
        </span>
      </div>
      {open && (
        <div className="combo-menu" role="listbox">
          {found.length === 0 ? (
            <div className="combo-empty">{tr('No users found')}</div>
          ) : (
            found.map((user) => (
              <button
                className="combo-option"
                type="button"
                role="option"
                key={user.id}
                onMouseDown={(event) => event.preventDefault()}
                onClick={() => {
                  onPick(user.id);
                  setQuery('');
                  setOpen(false);
                }}
              >
                <span className="admin-avatar" aria-hidden="true">
                  {initials(user.displayName)}
                </span>
                <span className="combo-option-text">
                  <span className="combo-option-name">{user.displayName}</span>
                  <span className="combo-option-sub">{userSub(user)}</span>
                </span>
              </button>
            ))
          )}
        </div>
      )}
    </div>
  );
}

function initials(name: string): string {
  const parts = name.trim().split(/\s+/);
  const first = parts[0]?.charAt(0) ?? '';
  const second = parts[1]?.charAt(0) ?? '';
  return (first + second).toUpperCase();
}

function roleLabel(role: string): string {
  if (role === 'admin') return tr('Administrator');
  if (role === 'user') return tr('User');
  return tr('Guest');
}

function userSub(user: UserSummary): string {
  return `${user.externalId} · ${roleLabel(user.role)}`;
}
