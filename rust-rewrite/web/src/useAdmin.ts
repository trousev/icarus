// Admin screen data: people and groups, loaded when the screen opens.
//
// The sidebar list and the detail pane live on opposite sides of the layout, so the state they
// share belongs to neither of them.

import { useEffect, useState } from 'react';
import {
  addGroupMember,
  createGroup,
  deleteGroup,
  listGroups,
  listUsers,
  removeGroupMember,
  renameGroup,
  startImpersonation,
  updateUserRole,
  type GroupSummary,
  type UserSummary,
} from './api';

export type AdminSelection = { type: 'user'; id: string } | { type: 'group'; id: string };

export type AdminController = {
  users: UserSummary[];
  groups: GroupSummary[];
  selection: AdminSelection | null;
  select: (selection: AdminSelection) => void;
  query: string;
  setQuery: (query: string) => void;
  error: string | null;
  creatingGroup: boolean;
  beginCreateGroup: () => void;
  cancelCreateGroup: () => void;
  createGroup: (name: string) => Promise<void>;
  renameGroup: (id: string, name: string) => Promise<void>;
  deleteGroup: (id: string) => Promise<void>;
  addMember: (groupId: string, userId: string) => Promise<void>;
  removeMember: (groupId: string, userId: string) => Promise<void>;
  setRole: (userId: string, role: string) => Promise<void>;
  impersonate: (userId: string) => Promise<void>;
};

function messageOf(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause);
}

function defaultSelection(
  users: UserSummary[],
  groups: GroupSummary[],
): AdminSelection | null {
  const user = users[0];
  if (user !== undefined) return { type: 'user', id: user.id };
  const group = groups[0];
  if (group !== undefined) return { type: 'group', id: group.id };
  return null;
}

function sortGroups(groups: GroupSummary[]): GroupSummary[] {
  return [...groups].sort((left, right) => left.name.localeCompare(right.name, 'ru'));
}

/// Loads the users and groups when the admin screen opens; `null` means it stays closed.
/// `onIdentityChange` is called after the panel starts impersonating somebody, so the app can
/// swap the profile and the chats for the target.
export function useAdmin(
  active: boolean,
  onIdentityChange: () => Promise<void>,
): AdminController {
  const [users, setUsers] = useState<UserSummary[]>([]);
  const [groups, setGroups] = useState<GroupSummary[]>([]);
  const [selection, setSelection] = useState<AdminSelection | null>(null);
  const [query, setQuery] = useState('');
  const [error, setError] = useState<string | null>(null);
  const [creatingGroup, setCreatingGroup] = useState(false);

  useEffect(() => {
    if (!active) return;
    let cancelled = false;
    (async () => {
      try {
        const [nextUsers, nextGroups] = await Promise.all([listUsers(), listGroups()]);
        if (cancelled) return;
        setUsers(nextUsers);
        setGroups(sortGroups(nextGroups));
        setSelection((current) => {
          const known =
            current?.type === 'user'
              ? nextUsers.some((user) => user.id === current.id)
              : current?.type === 'group'
                ? nextGroups.some((group) => group.id === current.id)
                : false;
          return known ? current : defaultSelection(nextUsers, nextGroups);
        });
      } catch (cause) {
        if (!cancelled) setError(messageOf(cause));
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [active]);

  async function run(action: () => Promise<void>): Promise<void> {
    try {
      await action();
      setError(null);
    } catch (cause) {
      setError(messageOf(cause));
    }
  }

  return {
    users,
    groups,
    selection,
    select: setSelection,
    query,
    setQuery,
    error,
    creatingGroup,
    beginCreateGroup: () => setCreatingGroup(true),
    cancelCreateGroup: () => setCreatingGroup(false),
    createGroup: (name) =>
      run(async () => {
        const group = await createGroup(name);
        setGroups((prev) => sortGroups([...prev, group]));
        setSelection({ type: 'group', id: group.id });
        setCreatingGroup(false);
      }),
    renameGroup: (id, name) =>
      run(async () => {
        const group = await renameGroup(id, name);
        setGroups((prev) =>
          sortGroups(prev.map((item) => (item.id === id ? group : item))),
        );
      }),
    deleteGroup: (id) =>
      run(async () => {
        await deleteGroup(id);
        const next = groups.filter((group) => group.id !== id);
        setGroups(next);
        setSelection((current) =>
          current?.type === 'group' && current.id === id
            ? defaultSelection(users, next)
            : current,
        );
      }),
    addMember: (groupId, userId) =>
      run(async () => {
        await addGroupMember(groupId, userId);
        setGroups((prev) =>
          prev.map((group) =>
            group.id === groupId
              ? { ...group, memberIds: [...group.memberIds, userId] }
              : group,
          ),
        );
      }),
    removeMember: (groupId, userId) =>
      run(async () => {
        await removeGroupMember(groupId, userId);
        setGroups((prev) =>
          prev.map((group) =>
            group.id === groupId
              ? { ...group, memberIds: group.memberIds.filter((id) => id !== userId) }
              : group,
          ),
        );
      }),
    setRole: (userId, role) =>
      run(async () => {
        const updated = await updateUserRole(userId, role);
        setUsers((prev) =>
          prev.map((user) => (user.id === updated.id ? updated : user)),
        );
      }),
    impersonate: (userId) =>
      run(async () => {
        await startImpersonation(userId);
        await onIdentityChange();
      }),
  };
}

