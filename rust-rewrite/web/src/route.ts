// Panel URLs: the address bar names the open screen, so a reload or a shared link lands on the
// same chat, settings section or admin list instead of the welcome screen.

import { useLocation } from 'react-router';
import type { SettingsSection } from './Settings';

export type PanelRoute =
  | { view: 'chat'; chatId: string | null }
  | { view: 'settings'; section: SettingsSection }
  | { view: 'admin' }
  | { view: 'providers' }
  | { view: 'unknown' };

/// `/` and `/chats` are the new chat screen, `/chats/{id}` an open chat.
export const NEW_CHAT_PATH = '/chats';
export const ADMIN_PATH = '/admin';
export const PROVIDERS_PATH = '/providers';

export function chatPath(id: string): string {
  return `/chats/${id}`;
}

export function settingsPath(section: SettingsSection): string {
  return `/settings/${section}`;
}

export function parseRoute(pathname: string): PanelRoute {
  if (pathname === '/' || pathname === NEW_CHAT_PATH) return { view: 'chat', chatId: null };
  if (pathname === ADMIN_PATH) return { view: 'admin' };
  if (pathname === PROVIDERS_PATH) return { view: 'providers' };
  if (pathname === '/settings') return { view: 'settings', section: 'personal' };
  if (pathname === settingsPath('personal')) return { view: 'settings', section: 'personal' };
  if (pathname === settingsPath('security')) return { view: 'settings', section: 'security' };
  const chat = /^\/chats\/([^/]+)$/.exec(pathname);
  if (chat !== null) return { view: 'chat', chatId: chat[1] ?? null };
  return { view: 'unknown' };
}

export function useRoute(): PanelRoute {
  return parseRoute(useLocation().pathname);
}
