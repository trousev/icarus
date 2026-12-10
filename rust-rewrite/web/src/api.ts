// Panel API client: "Recent", the history and the stream of one turn.

import type { ChatAttachment } from './bindings/ChatAttachment';
import type { ChatDetail } from './bindings/ChatDetail';
import type { ChatFolder } from './bindings/ChatFolder';
import type { ChatSummary } from './bindings/ChatSummary';
import type { GroupSummary } from './bindings/GroupSummary';
import type { Profile } from './bindings/Profile';
import type { ProviderSummary } from './bindings/ProviderSummary';
import type { UserSummary } from './bindings/UserSummary';
import { tr } from './i18n';

export type { ChatAttachment } from './bindings/ChatAttachment';
export type { ChatDetail } from './bindings/ChatDetail';
export type { ChatFolder } from './bindings/ChatFolder';
export type { ChatMessage } from './bindings/ChatMessage';
export type { ChatSummary } from './bindings/ChatSummary';
export type { ChatTool } from './bindings/ChatTool';
export type { GroupSummary } from './bindings/GroupSummary';
export type { Impersonation } from './bindings/Impersonation';
export type { Profile } from './bindings/Profile';
export type { ProviderSummary } from './bindings/ProviderSummary';
export type { UserSummary } from './bindings/UserSummary';

export async function listChats(): Promise<ChatSummary[]> {
  return request<ChatSummary[]>('/api/chats');
}

export async function listFolders(): Promise<ChatFolder[]> {
  return request<ChatFolder[]>('/api/folders');
}

export async function createFolder(name: string, chatId?: string): Promise<ChatFolder> {
  return request<ChatFolder>('/api/folders', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ name, chatId }),
  });
}

export type ChatChanges = {
  title?: string;
  pinned?: boolean;
  folderId?: string | null;
};

/// Rename, pin or move a chat. Missing fields stay unchanged.
export async function updateChat(id: string, changes: ChatChanges): Promise<ChatSummary> {
  return request<ChatSummary>(`/api/chats/${id}`, {
    method: 'PATCH',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(changes),
  });
}

export async function createChat(title: string): Promise<ChatSummary> {
  return request<ChatSummary>('/api/chats', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ title }),
  });
}

export async function listUsers(): Promise<UserSummary[]> {
  return request<UserSummary[]>('/api/users');
}

/// Change a person's access level: `guest`, `user` or `admin`.
export async function updateUserRole(id: string, role: string): Promise<UserSummary> {
  return request<UserSummary>(`/api/users/${id}`, {
    method: 'PATCH',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ role }),
  });
}

/// View the panel as another person; an administrator-only call.
export async function startImpersonation(userId: string): Promise<void> {
  await send(`/api/impersonation/${userId}`, { method: 'POST' });
}

/// Leave the impersonated person's view.
export async function stopImpersonation(): Promise<void> {
  await send('/api/impersonation', { method: 'DELETE' });
}

export async function listGroups(): Promise<GroupSummary[]> {
  return request<GroupSummary[]>('/api/groups');
}

export async function createGroup(name: string): Promise<GroupSummary> {
  return request<GroupSummary>('/api/groups', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ name }),
  });
}

export async function renameGroup(id: string, name: string): Promise<GroupSummary> {
  return request<GroupSummary>(`/api/groups/${id}`, {
    method: 'PATCH',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ name }),
  });
}

export async function deleteGroup(id: string): Promise<void> {
  await send(`/api/groups/${id}`, { method: 'DELETE' });
}

export async function addGroupMember(groupId: string, userId: string): Promise<void> {
  await send(`/api/groups/${groupId}/members/${userId}`, { method: 'PUT' });
}

export async function removeGroupMember(groupId: string, userId: string): Promise<void> {
  await send(`/api/groups/${groupId}/members/${userId}`, { method: 'DELETE' });
}

/// The signed-in person: the account button and the settings screen.
export async function getProfile(): Promise<Profile> {
  return request<Profile>('/api/profile');
}

/// Save the interface language. Only `ru` and `en` are supported.
export async function updateProfile(changes: { uiLanguage: string }): Promise<Profile> {
  return request<Profile>('/api/profile', {
    method: 'PATCH',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(changes),
  });
}

/// Replace the avatar. The body is the image itself; its type goes into `Content-Type`.
export async function uploadAvatar(file: File): Promise<Profile> {
  const response = await fetch('/api/profile/avatar', {
    method: 'PUT',
    headers: { 'Content-Type': file.type },
    body: file,
  });
  if (!response.ok) throw new Error(await errorMessage(response));
  return response.json() as Promise<Profile>;
}

export async function clearAvatar(): Promise<Profile> {
  return request<Profile>('/api/profile/avatar', { method: 'DELETE' });
}

export async function getChat(id: string): Promise<ChatDetail> {
  return request<ChatDetail>(`/api/chats/${id}`);
}

export async function markChatRead(id: string): Promise<void> {
  await send(`/api/chats/${id}/read`, { method: 'POST' });
}

export async function uploadAttachments(
  chatId: string,
  files: File[],
): Promise<ChatAttachment[]> {
  const body = new FormData();
  for (const file of files) body.append('file', file);
  const response = await fetch(`/api/chats/${chatId}/attachments`, {
    method: 'POST',
    body,
  });
  if (!response.ok) throw new Error(await errorMessage(response));
  return response.json() as Promise<ChatAttachment[]>;
}

export type StreamEvent =
  | { type: 'delta'; text: string }
  | { type: 'thinking_delta'; text: string }
  | { type: 'tool_start'; id: string; name: string; arg: string }
  | { type: 'tool_end'; id: string; result: string; is_error: boolean }
  | { type: 'done' }
  | { type: 'error'; message: string };

/// One pi turn: events go into `onEvent`, `done` ends it. A refused turn ends it too and returns
/// the reason: the feed has it as a message, unless the turn died before the history was saved.
export async function streamMessage(
  chatId: string,
  text: string,
  attachmentIds: string[],
  onEvent: (event: StreamEvent) => void,
): Promise<string | null> {
  const response = await fetch(`/api/chats/${chatId}/messages`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ text, attachmentIds }),
  });
  if (!response.ok) throw new Error(await errorMessage(response));
  if (response.body === null) throw new Error(tr('the server did not return a response stream'));

  const reader = response.body.getReader();
  const decoder = new TextDecoder();
  let buffer = '';
  for (;;) {
    const { done, value } = await reader.read();
    if (done) return null;
    buffer += decoder.decode(value, { stream: true });
    let boundary = buffer.indexOf('\n\n');
    while (boundary !== -1) {
      const block = buffer.slice(0, boundary);
      buffer = buffer.slice(boundary + 2);
      for (const rawLine of block.split('\n')) {
        const line = rawLine.replace(/\r$/, '');
        if (!line.startsWith('data: ')) continue;
        const event = JSON.parse(line.slice('data: '.length)) as StreamEvent;
        if (event.type === 'error') return event.message;
        if (event.type === 'done') return null;
        onEvent(event);
      }
      boundary = buffer.indexOf('\n\n');
    }
  }
}

async function request<T>(url: string, init?: RequestInit): Promise<T> {
  const response = await fetch(url, init);
  if (!response.ok) throw new Error(await errorMessage(response));
  return response.json() as Promise<T>;
}

/// A request whose reply is not read: the status decides.
async function send(url: string, init?: RequestInit): Promise<void> {
  const response = await fetch(url, init);
  if (!response.ok) throw new Error(await errorMessage(response));
}

async function errorMessage(response: Response): Promise<string> {
  try {
    const body = (await response.json()) as { error?: { message?: string } };
    return body.error?.message ?? response.statusText;
  } catch {
    return response.statusText;
  }
}

/// An AI provider as the panel sends it. The key is only written, never read back.
export type ProviderInput = {
  kind: string;
  name: string;
  url: string;
  key: string;
  models: string[];
};

export async function listProviders(): Promise<ProviderSummary[]> {
  return request<ProviderSummary[]>('/api/providers');
}

export async function createProvider(input: ProviderInput): Promise<ProviderSummary> {
  return request<ProviderSummary>('/api/providers', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(input),
  });
}

/// Edit a provider. Without `key` the stored one stays.
export async function updateProvider(
  slug: string,
  changes: Omit<Partial<ProviderInput>, 'key'> & { key?: string },
): Promise<ProviderSummary> {
  return request<ProviderSummary>(`/api/providers/${slug}`, {
    method: 'PATCH',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(changes),
  });
}

export async function activateProvider(slug: string): Promise<ProviderSummary> {
  return request<ProviderSummary>(`/api/providers/${slug}/activate`, { method: 'POST' });
}

export async function deleteProvider(slug: string): Promise<void> {
  return send(`/api/providers/${slug}`, { method: 'DELETE' });
}
