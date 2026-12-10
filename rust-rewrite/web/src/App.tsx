import {
  useEffect,
  useMemo,
  useRef,
  useState,
  type DragEvent as ReactDragEvent,
  type FormEvent,
  type MouseEvent as ReactMouseEvent,
  type RefObject,
} from 'react';
import { useNavigate } from 'react-router';
import {
  AttachIcon,
  ArrowLeftIcon,
  CheckIcon,
  ChevronDownIcon,
  ChevronLeftIcon,
  ChevronRightIcon,
  ChevronUpIcon,
  DotsIcon,
  DownloadIcon,
  FileIcon,
  FolderIcon,
  FolderMinusIcon,
  MenuIcon,
  PencilIcon,
  PinIcon,
  PlusIcon,
  ReasonIcon,
  SendIcon,
  SpinnerIcon,
  XIcon,
} from './Icons';
import { IcarusDefs, IcarusMark } from './Logo';
import { formatBytes, formatTime, hasLocaleOverride, isLocale, setLocale, tr, trn } from './i18n';
import { renderMarkdown } from './markdown';
import { Settings, type SettingsSection } from './Settings';
import { AdminDetail, AdminNav } from './AdminView';
import { Providers } from './Providers';
import { useAdmin } from './useAdmin';
import { SectionHeader } from './SectionHeader';
import {
  ADMIN_PATH,
  NEW_CHAT_PATH,
  PROVIDERS_PATH,
  chatPath,
  settingsPath,
  useRoute,
} from './route';
import {
  clearAvatar,
  createChat,
  createFolder,
  getChat,
  getProfile,
  listChats,
  listFolders,
  markChatRead,
  stopImpersonation,
  streamMessage,
  updateChat,
  updateProfile,
  uploadAttachments,
  uploadAvatar,
  type ChatAttachment,
  type ChatFolder,
  type ChatMessage,
  type ChatSummary,
  type ChatTool,
  type Impersonation,
  type Profile,
  type StreamEvent,
} from './api';

// The suggestions become the prompt, so they are translated when the card is rendered.
const SUGGESTIONS: { title: () => string; sub: () => string }[] = [
  {
    title: () => tr('Put together a palette for a warm dark theme'),
    sub: () => tr('A dark background and one accent'),
  },
  {
    title: () => tr('Suggest a minimal set of components'),
    sub: () => tr('For a chat interface'),
  },
  {
    title: () => tr('How to describe the voice of Icarus'),
    sub: () => tr('Tone, vocabulary and examples'),
  },
];

const SETTINGS_SECTIONS: { key: SettingsSection; label: () => string; soon?: boolean }[] = [
  { key: 'personal', label: () => tr('Personal settings') },
  { key: 'security', label: () => tr('Security'), soon: true },
];

/// The "Recent" heading — the same 34 characters and ellipsis as in the prototype.
function makeTitle(text: string): string {
  let clean = text.replace(/\s+/g, ' ').trim();
  if (clean.length > 34) clean = clean.slice(0, 34).replace(/[\s,.:;!?—-]+$/, '') + '…';
  return clean || tr('New chat');
}

function messageOf(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause);
}

type DraftAttachment = { file: File; url: string };
type LightboxState = { images: ChatAttachment[]; index: number };
type ChatMenuState = { chatId: string; right: number; top: number; bottom: number };

export default function App() {
  const navigate = useNavigate();
  const route = useRoute();
  const view = route.view;
  const activeId = route.view === 'chat' ? route.chatId : null;
  const settingsSection: SettingsSection =
    route.view === 'settings' ? route.section : 'personal';
  const [chats, setChats] = useState<ChatSummary[]>([]);
  const [folders, setFolders] = useState<ChatFolder[]>([]);
  const [messages, setMessages] = useState<ChatMessage[]>([]);
  const [draft, setDraft] = useState('');
  const [pendingChatId, setPendingChatId] = useState<string | null>(null);
  const [drafts, setDrafts] = useState<DraftAttachment[]>([]);
  const [uploading, setUploading] = useState(false);
  const [dragging, setDragging] = useState(false);
  const [lightbox, setLightbox] = useState<LightboxState | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [collapsed, setCollapsed] = useState(false);
  const [drawer, setDrawer] = useState(false);
  const [mobile, setMobile] = useState(false);
  const [menu, setMenu] = useState<ChatMenuState | null>(null);
  const [pinnedCollapsed, setPinnedCollapsed] = useState(false);
  const [collapsedFolders, setCollapsedFolders] = useState<Set<string>>(() => new Set());
  const [draggedChatId, setDraggedChatId] = useState<string | null>(null);
  const [dropTarget, setDropTarget] = useState<string | null>(null);
  const [profileMenu, setProfileMenu] = useState(false);
  const [profile, setProfile] = useState<Profile | null>(null);
  const [identityVersion, setIdentityVersion] = useState(0);
  const admin = useAdmin(view === 'admin', adoptIdentity);

  const activeRef = useRef<string | null>(null);
  const loadRef = useRef(0);
  const threadRef = useRef<HTMLElement>(null);
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const draftsRef = useRef<DraftAttachment[]>([]);

  // The welcome screen is the panel root and a chat without messages; the thread of a chat that is
  // not open stays in memory but is not drawn.
  const welcome = activeId === null || messages.length === 0;
  const sending = pendingChatId !== null;
  const busy = sending || uploading;
  const typing = pendingChatId !== null && pendingChatId === activeId;
  const anyWorking = chats.some((chat) => chat.working);
  const signedIn = profile !== null && profile.role !== 'guest';

  useEffect(() => {
    if (!signedIn) return;
    let cancelled = false;
    (async () => {
      try {
        const [list, folderList] = await Promise.all([listChats(), listFolders()]);
        if (cancelled) return;
        // The chat the URL names is being read, whatever the list still says about it.
        setChats(
          list.map((chat) => (chat.id === activeRef.current ? { ...chat, unread: false } : chat)),
        );
        setFolders(folderList);
      } catch (cause) {
        if (!cancelled) setError(messageOf(cause));
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [signedIn, identityVersion]);

  // The URL names the open chat; a chat created by the composer is already in memory, so it
  // marks itself open before navigating and this effect leaves its stream alone.
  useEffect(() => {
    if (!signedIn || view !== 'chat') return;
    if (activeId === null) {
      activeRef.current = null;
      loadRef.current += 1;
      return;
    }
    if (activeRef.current === activeId) return;
    const id = activeId;
    activeRef.current = id;
    const request = ++loadRef.current;
    (async () => {
      try {
        const chat = await getChat(id);
        if (request !== loadRef.current) return;
        setMessages(chat.messages);
        setChats((prev) =>
          prev.map((item) =>
            item.id === chat.id ? { ...item, title: chat.title, unread: false } : item,
          ),
        );
        void markChatRead(chat.id).catch(() => undefined);
        setError(null);
      } catch (cause) {
        if (request === loadRef.current) setError(messageOf(cause));
      }
    })();
  }, [signedIn, view, activeId]);

  // A path the panel does not know is not worth keeping in the address bar.
  useEffect(() => {
    if (route.view === 'unknown') navigate(NEW_CHAT_PATH, { replace: true });
  }, [route.view, navigate]);

  useEffect(() => {
    let cancelled = false;
    getProfile()
      .then((next) => {
        if (cancelled) return;
        if (!hasLocaleOverride() && isLocale(next.uiLanguage)) setLocale(next.uiLanguage);
        setProfile(next);
      })
      .catch((cause: unknown) => {
        if (!cancelled) setError(messageOf(cause));
      });
    return () => {
      cancelled = true;
    };
  }, []);

  useEffect(() => {
    if (typeof window.matchMedia !== 'function') return;
    const query = window.matchMedia('(max-width: 860px)');
    const sync = () => {
      setMobile(query.matches);
      if (!query.matches) setDrawer(false);
    };
    sync();
    query.addEventListener('change', sync);
    return () => query.removeEventListener('change', sync);
  }, []);

  useEffect(() => {
    const el = textareaRef.current;
    if (el === null) return;
    el.style.height = 'auto';
    el.style.height = `${Math.min(el.scrollHeight, 168)}px`;
  }, [draft, activeId]);

  useEffect(() => {
    const el = threadRef.current;
    if (el === null) return;
    requestAnimationFrame(() => {
      el.scrollTop = el.scrollHeight;
    });
  }, [activeId, messages, pendingChatId]);

  useEffect(() => {
    draftsRef.current = drafts;
  }, [drafts]);

  useEffect(
    () => () => {
      for (const draft of draftsRef.current) URL.revokeObjectURL(draft.url);
    },
    [],
  );

  // While pi works, the statuses are refreshed every three seconds; at the same time
  // the unread mark is cleared from the open chat if the answer arrived while we were on it.
  useEffect(() => {
    if (!anyWorking) return;
    const timer = window.setInterval(() => {
      void (async () => {
        try {
          const list = await listChats();
          const active = activeRef.current;
          const current = active === null ? undefined : list.find((chat) => chat.id === active);
          if (current?.unread && active !== null) {
            current.unread = false;
            await markChatRead(active).catch(() => undefined);
          }
          setChats(list);
        } catch {
          // The next tick will try again.
        }
      })();
    }, 3000);
    return () => window.clearInterval(timer);
  }, [anyWorking]);

  useEffect(() => {
    if (lightbox === null) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        setLightbox(null);
        return;
      }
      if (event.key !== 'ArrowLeft' && event.key !== 'ArrowRight') return;
      event.preventDefault();
      setLightbox((prev) => {
        if (prev === null || prev.images.length < 2) return prev;
        const step = event.key === 'ArrowRight' ? 1 : -1;
        return {
          ...prev,
          index: (prev.index + step + prev.images.length) % prev.images.length,
        };
      });
    };
    document.addEventListener('keydown', onKeyDown);
    document.body.classList.add('lightbox-open');
    return () => {
      document.removeEventListener('keydown', onKeyDown);
      document.body.classList.remove('lightbox-open');
    };
  }, [lightbox]);

  useEffect(() => {
    const prevent = (event: DragEvent) => {
      if (event.dataTransfer !== null && Array.from(event.dataTransfer.types).includes('Files')) {
        event.preventDefault();
      }
    };
    document.addEventListener('dragover', prevent);
    document.addEventListener('drop', prevent);
    return () => {
      document.removeEventListener('dragover', prevent);
      document.removeEventListener('drop', prevent);
    };
  }, []);

  useEffect(() => {
    if (menu === null) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') setMenu(null);
    };
    const onResize = () => setMenu(null);
    document.addEventListener('keydown', onKeyDown);
    window.addEventListener('resize', onResize);
    return () => {
      document.removeEventListener('keydown', onKeyDown);
      window.removeEventListener('resize', onResize);
    };
  }, [menu]);

  useEffect(() => {
    if (!profileMenu) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') setProfileMenu(false);
    };
    const onClick = () => setProfileMenu(false);
    document.addEventListener('keydown', onKeyDown);
    document.addEventListener('click', onClick);
    return () => {
      document.removeEventListener('keydown', onKeyDown);
      document.removeEventListener('click', onClick);
    };
  }, [profileMenu]);

  function enterAdmin() {
    setProfileMenu(false);
    navigate(ADMIN_PATH);
    setDrawer(false);
    setMenu(null);
  }

  function enterSettings() {
    setProfileMenu(false);
    navigate(settingsPath('personal'));
    setDrawer(false);
    setMenu(null);
  }

  function enterProviders() {
    setProfileMenu(false);
    navigate(PROVIDERS_PATH);
    setDrawer(false);
    setMenu(null);
  }

  // Back from the sidelong screens to the chat they were opened from.
  function backToChats() {
    const last = activeRef.current;
    navigate(last === null ? NEW_CHAT_PATH : chatPath(last));
    setDrawer(false);
  }

  /// The impersonation cookie changed: everything the panel shows belongs to the other person.
  async function adoptIdentity() {
    navigate(NEW_CHAT_PATH);
    setProfileMenu(false);
    setMenu(null);
    setChats([]);
    setDraft('');
    setProfile(await getProfile());
    setIdentityVersion((version) => version + 1);
  }

  async function leaveImpersonation() {
    try {
      await stopImpersonation();
      await adoptIdentity();
    } catch (cause) {
      setError(messageOf(cause));
    }
  }

  async function changeAvatar(file: File) {
    setProfile(await uploadAvatar(file));
  }

  async function removeAvatar() {
    setProfile(await clearAvatar());
  }

  async function changeUiLanguage(language: string) {
    if (!isLocale(language)) return;
    const next = await updateProfile({ uiLanguage: language });
    setLocale(language);
    setProfile(next);
  }

  function openChat(id: string) {
    navigate(chatPath(id));
    setDrawer(false);
  }

  function newChat() {
    navigate(NEW_CHAT_PATH);
    setDraft('');
    for (const draft of drafts) URL.revokeObjectURL(draft.url);
    setDrafts([]);
    setError(null);
    setDrawer(false);
    requestAnimationFrame(() => textareaRef.current?.focus());
  }

  function openMenu(event: ReactMouseEvent<HTMLButtonElement>, chat: ChatSummary) {
    event.stopPropagation();
    if (menu?.chatId === chat.id) {
      setMenu(null);
      return;
    }
    const rect = event.currentTarget.getBoundingClientRect();
    setMenu({
      chatId: chat.id,
      right: Math.max(8, window.innerWidth - rect.right),
      top: rect.bottom + 6,
      bottom: window.innerHeight - rect.top + 6,
    });
  }

  async function togglePin(chat: ChatSummary) {
    setMenu(null);
    try {
      const updated = await updateChat(chat.id, { pinned: !chat.pinned });
      setChats((prev) => prev.map((item) => (item.id === updated.id ? updated : item)));
    } catch (cause) {
      setError(messageOf(cause));
    }
  }

  async function moveToFolder(chat: ChatSummary, folder: ChatFolder) {
    setMenu(null);
    setCollapsedFolders((prev) => {
      const next = new Set(prev);
      next.delete(folder.id);
      return next;
    });
    await patchChat(chat, { folderId: folder.id });
  }

  async function removeFromFolder(chat: ChatSummary) {
    setMenu(null);
    await patchChat(chat, { folderId: null });
  }

  async function renameChat(chat: ChatSummary, title: string) {
    setMenu(null);
    if (title.trim() === '' || title.trim() === chat.title) return;
    await patchChat(chat, { title: title.trim() });
  }

  async function createChatFolder(chat: ChatSummary, name: string) {
    setMenu(null);
    try {
      const folder = await createFolder(name.trim(), chat.id);
      setFolders((prev) => [...prev, folder]);
      setChats((prev) =>
        prev.map((item) =>
          item.id === chat.id ? { ...item, folderId: folder.id, pinned: false } : item,
        ),
      );
      setCollapsedFolders((prev) => {
        const next = new Set(prev);
        next.delete(folder.id);
        return next;
      });
    } catch (cause) {
      setError(messageOf(cause));
    }
  }

  async function patchChat(
    chat: ChatSummary,
    changes: { title?: string; pinned?: boolean; folderId?: string | null },
  ) {
    try {
      const updated = await updateChat(chat.id, changes);
      setChats((prev) => prev.map((item) => (item.id === updated.id ? updated : item)));
    } catch (cause) {
      setError(messageOf(cause));
    }
  }

  function toggleFolder(id: string) {
    setCollapsedFolders((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  }

  function startChatDrag(event: ReactDragEvent<HTMLButtonElement>, chat: ChatSummary) {
    event.dataTransfer.effectAllowed = 'move';
    event.dataTransfer.setData('text/plain', chat.id);
    setDraggedChatId(chat.id);
  }

  function endChatDrag() {
    setDraggedChatId(null);
    setDropTarget(null);
  }

  function allowChatDrop(event: ReactDragEvent<HTMLElement>, target: string) {
    if (draggedChatId === null && !event.dataTransfer.types.includes('text/plain')) return;
    event.preventDefault();
    event.dataTransfer.dropEffect = 'move';
    setDropTarget(target);
  }

  function leaveChatDrop(event: ReactDragEvent<HTMLElement>, target: string) {
    if (event.currentTarget.contains(event.relatedTarget as Node | null)) return;
    setDropTarget((prev) => (prev === target ? null : prev));
  }

  function dropChat(event: ReactDragEvent<HTMLElement>, target: string) {
    event.preventDefault();
    const id = event.dataTransfer.getData('text/plain') || draggedChatId;
    setDraggedChatId(null);
    setDropTarget(null);
    if (id === null) return;
    const chat = chats.find((item) => item.id === id);
    if (chat === undefined) return;

    if (target === 'pinned') {
      if (!chat.pinned) void patchChat(chat, { pinned: true });
      return;
    }
    if (target === 'recent') {
      if (chat.pinned || chat.folderId) {
        void patchChat(chat, { pinned: false, folderId: null });
      }
      return;
    }
    const folder = folders.find((item) => item.id === target);
    if (folder !== undefined && (chat.folderId !== folder.id || chat.pinned)) {
      void moveToFolder(chat, folder);
    }
  }

  function addFiles(files: FileList | File[]) {
    const list = Array.from(files);
    if (list.length === 0) return;
    setDrafts((prev) => [
      ...prev,
      ...list.map((file) => ({ file, url: URL.createObjectURL(file) })),
    ]);
  }

  function removeDraft(index: number) {
    setDrafts((prev) => {
      const draft = prev[index];
      if (draft !== undefined) URL.revokeObjectURL(draft.url);
      return prev.filter((_, position) => position !== index);
    });
  }

  function handleDragOver(event: ReactDragEvent<HTMLDivElement>) {
    if (!Array.from(event.dataTransfer.types).includes('Files')) return;
    event.preventDefault();
    setDragging(true);
  }

  function handleDragLeave(event: ReactDragEvent<HTMLDivElement>) {
    if (event.currentTarget.contains(event.relatedTarget as Node | null)) return;
    setDragging(false);
  }

  function handleDrop(event: ReactDragEvent<HTMLDivElement>) {
    if (!Array.from(event.dataTransfer.types).includes('Files')) return;
    event.preventDefault();
    setDragging(false);
    addFiles(event.dataTransfer.files);
  }

  function openImage(attachment: ChatAttachment) {
    const images = messages.flatMap((message) =>
      (message.attachments ?? []).filter((item) => item.kind === 'image'),
    );
    const index = images.findIndex((item) => item.id === attachment.id);
    setLightbox({ images, index: index < 0 ? 0 : index });
  }

  async function send(raw?: string) {
    const text = (raw ?? draft).trim();
    if ((text === '' && drafts.length === 0) || busy) return;

    let chatId = activeId;
    setError(null);
    try {
      if (chatId === null) {
        const title = makeTitle(text || drafts[0]?.file.name || tr('Attachment'));
        const chat = await createChat(title);
        chatId = chat.id;
        activeRef.current = chat.id;
        setChats((prev) => [chat, ...prev]);
        setMessages([]);
        navigate(chatPath(chat.id));
      }
      const id: string = chatId;

      let uploaded: ChatAttachment[] = [];
      if (drafts.length > 0) {
        setUploading(true);
        try {
          uploaded = await uploadAttachments(
            id,
            drafts.map((draft) => draft.file),
          );
        } finally {
          setUploading(false);
        }
      }

      for (const draft of drafts) URL.revokeObjectURL(draft.url);
      setDrafts([]);
      setDraft('');
      setMessages((prev) => [
        ...prev,
        {
          role: 'user',
          text,
          ts: Date.now(),
          thinking: null,
          thinkingSeconds: null,
          tools: [],
          attachments: uploaded,
          error: null,
        },
      ]);
      setChats((prev) =>
        prev.map((chat) => (chat.id === id ? { ...chat, working: true, unread: false } : chat)),
      );
      setPendingChatId(id);
      requestAnimationFrame(() => textareaRef.current?.focus());

      let finished = false;
      let failure: string | null = null;
      try {
        failure = await streamMessage(
          id,
          text,
          uploaded.map((attachment) => attachment.id),
          (event) => {
            if (activeRef.current !== id) return;
            setMessages((prev) => applyStreamEvent(prev, event));
          },
        );
        finished = true;
      } catch (cause) {
        setError(messageOf(cause));
      }
      setPendingChatId((prev) => (prev === id ? null : prev));
      setChats((prev) =>
        prev.map((chat) => (chat.id === id ? { ...chat, working: false } : chat)),
      );

      if (finished) {
        if (activeRef.current === id) {
          setChats((prev) =>
            prev.map((chat) => (chat.id === id ? { ...chat, unread: false } : chat)),
          );
          await markChatRead(id).catch(() => undefined);
        }
        setChats(await listChats());
        if (activeRef.current === id) {
          const chat = await getChat(id);
          if (activeRef.current === id) {
            setMessages(chat.messages);
            // A turn that died before its history was saved has no message to show it.
            if (failure !== null && !chat.messages.some((message) => message.error !== null)) {
              setError(failure);
            }
          }
        }
      }
    } catch (cause) {
      setError(messageOf(cause));
      setUploading(false);
      setPendingChatId(null);
      if (chatId !== null) {
        setChats((prev) =>
          prev.map((chat) => (chat.id === chatId ? { ...chat, working: false } : chat)),
        );
      }
    }
  }

  const pinnedChats = chats.filter((chat) => chat.pinned);
  const recentChats = chats.filter((chat) => !chat.pinned && !chat.folderId);
  const sortedFolders = useMemo(
    () => [...folders].sort((left, right) => left.name.localeCompare(right.name, 'ru')),
    [folders],
  );
  const menuChat = menu === null ? undefined : chats.find((chat) => chat.id === menu.chatId);
  const impersonating = profile?.impersonating ?? null;
  const banner =
    impersonating === null ? null : (
      <ImpersonationBanner impersonating={impersonating} onStop={() => void leaveImpersonation()} />
    );
  const accountAvatar =
    profile === null || profile.avatarUrl === null ? (
      tr('You').charAt(0)
    ) : (
      <img src={profile.avatarUrl} alt="" />
    );

  const renderRow = (chat: ChatSummary) => (
    <ChatRow
      key={chat.id}
      chat={chat}
      active={chat.id === activeId}
      menuOpen={menu?.chatId === chat.id}
      dragging={draggedChatId === chat.id}
      onOpen={() => void openChat(chat.id)}
      onMenu={(event) => openMenu(event, chat)}
      onDragStart={(event) => startChatDrag(event, chat)}
      onDragEnd={endChatDrag}
    />
  );

  if (profile !== null && !signedIn) {
    return (
      <>
        <IcarusDefs />
        {banner}
        <GuestScreen withBanner={impersonating !== null} />
      </>
    );
  }

  const appClass = [
    'app',
    collapsed ? 'nav-collapsed' : '',
    drawer ? 'drawer-open' : '',
    impersonating === null ? '' : 'with-banner',
  ]
    .filter(Boolean)
    .join(' ');

  return (
    <>
      <IcarusDefs />
      {banner}
      <div className={appClass} id="app">
        {drawer && <div className="scrim" onClick={() => setDrawer(false)} />}

        <aside className="sidebar" id="sidebar" aria-label={tr('Sidebar')}>
          <div className="sidebar-head">
            <button
              className="brand"
              type="button"
              id="brandBtn"
              aria-label={tr('Icarus — new chat')}
              onClick={view === 'chat' ? newChat : backToChats}
            >
              <IcarusMark />
              <span className="brand-name">Icarus</span>
            </button>
            <button
              className="icon-btn"
              type="button"
              id="collapseBtn"
              aria-label={tr('Collapse sidebar')}
              onClick={() => (mobile ? setDrawer(false) : setCollapsed(true))}
            >
              <ChevronLeftIcon />
            </button>
          </div>

          <button
            className="new-chat"
            type="button"
            id="newChatBtn"
            hidden={view !== 'chat'}
            onClick={newChat}
          >
            <PlusIcon />
            {tr('New chat')}
          </button>
          <button
            className="new-chat admin-back"
            type="button"
            hidden={view === 'chat'}
            onClick={backToChats}
          >
            <ArrowLeftIcon />
            <span>{tr('Back to chats')}</span>
          </button>

          {view === 'admin' && (
            <AdminNav
              admin={admin}
              role={profile?.role ?? 'guest'}
              onNavigate={() => setDrawer(false)}
            />
          )}

          <nav
            className="chat-nav admin-nav"
            id="settingsNav"
            aria-label={tr('Settings')}
            hidden={view !== 'settings'}
          >
            {SETTINGS_SECTIONS.map((section) => {
              const active = settingsSection === section.key;
              return (
                <button
                  className={`admin-row${active ? ' active' : ''}`}
                  type="button"
                  key={section.key}
                  aria-current={active ? 'true' : undefined}
                  onClick={() => {
                    navigate(settingsPath(section.key));
                    if (mobile) setDrawer(false);
                  }}
                >
                  <span className="admin-row-text">
                    <span className="admin-row-name">{section.label()}</span>
                  </span>
                  {section.soon === true && (
                    <span className="menu-soon">{tr('soon')}</span>
                  )}
                </button>
              );
            })}
          </nav>

          <nav
            className="chat-nav admin-nav"
            id="providersNav"
            aria-label={tr('AI capabilities')}
            hidden={view !== 'providers'}
          >
            <div className="chat-group-label">{tr('General')}</div>
            <button
              className="admin-row active"
              type="button"
              aria-current="true"
              onClick={() => {
                if (mobile) setDrawer(false);
              }}
            >
              <span className="admin-row-text">
                <span className="admin-row-name">{tr('Providers')}</span>
              </span>
            </button>
            <div className="chat-group-label">{tr('MCP')}</div>
            <div className="folder-empty">{tr('soon')}</div>
            <div className="chat-group-label">{tr('Modules')}</div>
            <div className="folder-empty">{tr('soon')}</div>
          </nav>

          <nav
            className="chat-nav"
            id="chatNav"
            aria-label={tr('Chat history')}
            hidden={view !== 'chat'}
          >
            {(pinnedChats.length > 0 || draggedChatId !== null) && (
              <section
                className={`chat-section${dropTarget === 'pinned' ? ' drop-active' : ''}`}
                onDragOver={(event) => allowChatDrop(event, 'pinned')}
                onDragLeave={(event) => leaveChatDrop(event, 'pinned')}
                onDrop={(event) => dropChat(event, 'pinned')}
              >
                <SectionHeader
                  label={tr('Pinned')}
                  collapsed={pinnedCollapsed}
                  onToggle={() => setPinnedCollapsed((value) => !value)}
                  dropActive={dropTarget === 'pinned'}
                />
                {!pinnedCollapsed && pinnedChats.map(renderRow)}
              </section>
            )}

            {sortedFolders.map((folder) => {
              const folderChats = chats.filter(
                (chat) => !chat.pinned && chat.folderId === folder.id,
              );
              const isCollapsed = collapsedFolders.has(folder.id);
              return (
                <section
                  className={`chat-section${dropTarget === folder.id ? ' drop-active' : ''}`}
                  key={folder.id}
                  onDragOver={(event) => allowChatDrop(event, folder.id)}
                  onDragLeave={(event) => leaveChatDrop(event, folder.id)}
                  onDrop={(event) => dropChat(event, folder.id)}
                >
                  <SectionHeader
                    label={folder.name}
                    collapsed={isCollapsed}
                    onToggle={() => toggleFolder(folder.id)}
                    dropActive={dropTarget === folder.id}
                  />
                  {!isCollapsed &&
                    (folderChats.length > 0 ? (
                      folderChats.map(renderRow)
                    ) : (
                      <div className="folder-empty">{tr('The folder is empty')}</div>
                    ))}
                </section>
              );
            })}

            {(recentChats.length > 0 || draggedChatId !== null) && (
              <section
                className={`chat-section${dropTarget === 'recent' ? ' drop-active' : ''}`}
                onDragOver={(event) => allowChatDrop(event, 'recent')}
                onDragLeave={(event) => leaveChatDrop(event, 'recent')}
                onDrop={(event) => dropChat(event, 'recent')}
              >
                <div
                  className={`chat-group-label${dropTarget === 'recent' ? ' drop-target' : ''}`}
                >
                  {tr('Recent')}
                </div>
                {recentChats.map(renderRow)}
              </section>
            )}
          </nav>

          <div className="sidebar-foot">
            <button
              className="account"
              type="button"
              id="profileBtn"
              aria-haspopup="menu"
              aria-expanded={profileMenu}
              aria-controls="profileMenu"
              onClick={(event) => {
                event.stopPropagation();
                setProfileMenu((open) => !open);
              }}
            >
              <span className="avatar" aria-hidden="true">
                {accountAvatar}
              </span>
              <span className="account-text">
                <span className="account-name">{tr('You')}</span>
                <span className="account-meta">{tr('Local profile')}</span>
              </span>
              <ChevronUpIcon />
            </button>

            {profileMenu && (
              <div className="profile-menu" id="profileMenu" role="menu" aria-label={tr('Profile menu')}>
                <div className="menu-head">
                  <span className="avatar" aria-hidden="true">
                    {accountAvatar}
                  </span>
                  <span className="menu-identity">
                    <span className="account-name">{tr('You')}</span>
                    <span className="account-meta">{tr('Local profile')}</span>
                  </span>
                </div>
                <div className="menu-sep" role="separator" />
                {profile?.role === 'admin' && (
                  <button
                    className="menu-item"
                    type="button"
                    role="menuitem"
                    onClick={enterProviders}
                  >
                    {tr('AI capabilities')}
                  </button>
                )}
                <button className="menu-item" type="button" role="menuitem" onClick={enterAdmin}>
                  {tr('Users and groups')}
                </button>
                <button className="menu-item" type="button" role="menuitem" onClick={enterSettings}>
                  {tr('Settings')}
                </button>
              </div>
            )}
          </div>
        </aside>

        <main className="main" id="main">
          <button
            className="menu-btn"
            type="button"
            id="menuBtn"
            aria-label={tr('Open the chat list')}
            aria-controls="sidebar"
            aria-expanded={mobile ? drawer : !collapsed}
            onClick={() => (mobile ? setDrawer((open) => !open) : setCollapsed(false))}
          >
            <MenuIcon />
          </button>

          {view === 'admin' && (
            <AdminDetail admin={admin} role={profile?.role ?? 'guest'} />
          )}

          {view === 'providers' && (
            <div className="admin" id="providersView">
              <div className="admin-inner">
                <Providers />
              </div>
            </div>
          )}

          <div className="admin" id="settingsView" hidden={view !== 'settings'}>
            <div className="admin-inner">
              <Settings
                profile={profile}
                section={settingsSection}
                onAvatarChange={changeAvatar}
                onAvatarClear={removeAvatar}
                onUiLanguageChange={changeUiLanguage}
              />
            </div>
          </div>

          <div className="workspace" id="workspace" hidden={view !== 'chat'}>
            <div
              className="chat-col"
              id="chatCol"
              onDragOver={handleDragOver}
              onDragLeave={handleDragLeave}
              onDrop={handleDrop}
            >
              {dragging && (
                <div className="drop-overlay" id="dropOverlay">
                  <div className="drop-overlay-inner">
                    <AttachIcon />
                    <span>{tr('Drop files to attach them')}</span>
                  </div>
                </div>
              )}
              <section
                className="thread"
                id="thread"
                aria-label={tr('Conversation')}
                ref={threadRef}
              >
                <div className="thread-inner">
                  {welcome ? (
                    <div className="welcome" id="welcome">
                      <div className="welcome-mark">
                        <IcarusMark />
                      </div>
                      <h2>{tr('How can I help today?')}</h2>
                      <div className="hero-composer" id="heroComposer">
                        <Composer
                          hero
                          value={draft}
                          disabled={busy}
                          error={error}
                          textareaRef={textareaRef}
                          attachments={drafts}
                          onChange={setDraft}
                          onFiles={addFiles}
                          onRemoveAttachment={removeDraft}
                          onSend={() => void send()}
                        />
                      </div>
                      <div className="suggestions" id="suggestions">
                        {SUGGESTIONS.map((suggestion, index) => {
                          const title = suggestion.title();
                          return (
                            <button
                              className="suggestion"
                              type="button"
                              key={index}
                              onClick={() => void send(title)}
                            >
                              <span className="sug-num">
                                {String(index + 1).padStart(2, '0')}
                              </span>
                              <span className="sug-title">{title}</span>
                              <span className="sug-sub">{suggestion.sub()}</span>
                            </button>
                          );
                        })}
                      </div>
                    </div>
                  ) : (
                    <>
                      <div className="messages" id="messages">
                        {messages.map((message, index) => (
                          <Message key={index} message={message} onImageClick={openImage} />
                        ))}
                      </div>
                      {typing && <Typing />}
                    </>
                  )}
                </div>
              </section>

              {!welcome && (
                <Composer
                  value={draft}
                  disabled={busy}
                  error={error}
                  textareaRef={textareaRef}
                  attachments={drafts}
                  onChange={setDraft}
                  onFiles={addFiles}
                  onRemoveAttachment={removeDraft}
                  onSend={() => void send()}
                />
              )}
            </div>
          </div>
        </main>
      </div>
      {menu !== null && menuChat !== undefined && (
        <>
          <div className="chat-menu-scrim" onClick={() => setMenu(null)} />
          <ChatMenu
            chat={menuChat}
            folders={sortedFolders}
            right={menu.right}
            top={menu.top}
            bottom={menu.bottom}
            above={menu.bottom < menu.top}
            onPin={() => void togglePin(menuChat)}
            onRename={(title) => void renameChat(menuChat, title)}
            onMove={(folder) => void moveToFolder(menuChat, folder)}
            onCreateFolder={(name) => void createChatFolder(menuChat, name)}
            onRemoveFromFolder={() => void removeFromFolder(menuChat)}
          />
        </>
      )}
      {lightbox !== null && (
        <Lightbox
          images={lightbox.images}
          index={lightbox.index}
          onClose={() => setLightbox(null)}
          onStep={(step) =>
            setLightbox((prev) =>
              prev === null
                ? prev
                : {
                    ...prev,
                    index: (prev.index + step + prev.images.length) % prev.images.length,
                  },
            )
          }
        />
      )}
    </>
  );
}

function ImpersonationBanner({
  impersonating,
  onStop,
}: {
  impersonating: Impersonation;
  onStop: () => void;
}) {
  return (
    <div className="impersonation-banner" role="status">
      <span>{tr("You're impersonating {name}", { name: impersonating.login })}</span>
      <button type="button" onClick={onStop}>
        {tr('Stop impersonating')}
      </button>
    </div>
  );
}

function GuestScreen({ withBanner }: { withBanner: boolean }) {
  return (
    <div className={`guest${withBanner ? ' with-banner' : ''}`}>
      <div className="guest-inner">
        <span className="guest-mark" aria-hidden="true">
          <IcarusMark />
        </span>
        <h1>{tr('No access yet')}</h1>
        <p>{tr('Sorry, you have not been given access yet — but one day you certainly will be.')}</p>
      </div>
    </div>
  );
}

function ChatRow({
  chat,
  active,
  menuOpen,
  dragging,
  onOpen,
  onMenu,
  onDragStart,
  onDragEnd,
}: {
  chat: ChatSummary;
  active: boolean;
  menuOpen: boolean;
  dragging: boolean;
  onOpen: () => void;
  onMenu: (event: ReactMouseEvent<HTMLButtonElement>) => void;
  onDragStart: (event: ReactDragEvent<HTMLButtonElement>) => void;
  onDragEnd: () => void;
}) {
  const dot = chat.working
    ? ' is-working'
    : chat.unread && !active
      ? ' is-unread'
      : '';
  return (
    <div
      className={`chat-row${menuOpen ? ' menu-open' : ''}${dragging ? ' dragging' : ''}`}
      data-chat-id={chat.id}
    >
      <button
        className={`chat-item${active ? ' active' : ''}`}
        type="button"
        draggable
        aria-current={active ? 'page' : undefined}
        onClick={onOpen}
        onDragStart={onDragStart}
        onDragEnd={onDragEnd}
      >
        <span className="chat-lead" aria-hidden="true">
          <span className={`chat-dot${dot}`} />
        </span>
        <span className="chat-name od-truncate">{chat.title}</span>
      </button>
      <button
        className="chat-more"
        type="button"
        aria-label={tr('Chat actions: {name}', { name: chat.title })}
        aria-haspopup="menu"
        aria-expanded={menuOpen}
        onClick={onMenu}
      >
        <DotsIcon />
      </button>
    </div>
  );
}

type ChatMenuProps = {
  chat: ChatSummary;
  folders: ChatFolder[];
  right: number;
  top: number;
  bottom: number;
  above: boolean;
  onPin: () => void;
  onRename: (title: string) => void;
  onMove: (folder: ChatFolder) => void;
  onCreateFolder: (name: string) => void;
  onRemoveFromFolder: () => void;
};

function ChatMenu({
  chat,
  folders,
  right,
  top,
  bottom,
  above,
  onPin,
  onRename,
  onMove,
  onCreateFolder,
  onRemoveFromFolder,
}: ChatMenuProps) {
  const [submenu, setSubmenu] = useState(false);
  const [mode, setMode] = useState<'menu' | 'rename' | 'create'>('menu');
  const [title, setTitle] = useState(chat.title);
  const [folderName, setFolderName] = useState('');

  const style = { right, ...(above ? { bottom } : { top }) };

  if (mode === 'rename') {
    const submit = (event: FormEvent) => {
      event.preventDefault();
      onRename(title);
    };
    return (
      <div className="chat-menu" role="menu" style={style}>
        <form className="chat-rename" onSubmit={submit}>
          <input
            type="text"
            value={title}
            maxLength={80}
            aria-label={tr('New title')}
            autoFocus
            onChange={(event) => setTitle(event.target.value)}
          />
          <button type="submit">{tr('Save')}</button>
        </form>
      </div>
    );
  }

  const submitFolder = (event: FormEvent) => {
    event.preventDefault();
    const name = folderName.trim();
    if (name !== '') onCreateFolder(name);
  };

  return (
    <div className="chat-menu" role="menu" style={style}>
      <button
        className="chat-menu-item"
        type="button"
        role="menuitem"
        autoFocus
        onClick={() => setMode('rename')}
      >
        <PencilIcon />
        <span className="chat-menu-label">{tr('Rename')}</span>
      </button>
      <button className="chat-menu-item" type="button" role="menuitem" onClick={onPin}>
        <PinIcon />
        <span className="chat-menu-label">
          {chat.pinned ? tr('Unpin') : tr('Pin')}
        </span>
      </button>
      <button
        className="chat-menu-item has-sub"
        type="button"
        role="menuitem"
        aria-haspopup="true"
        aria-expanded={submenu}
        onClick={() => {
          setSubmenu((value) => !value);
          setMode('menu');
        }}
      >
        <FolderIcon />
        <span className="chat-menu-label">{tr('Move to a folder')}</span>
        <span className="chat-menu-caret" aria-hidden="true">
          <ChevronRightIcon />
        </span>
      </button>
      {submenu && (
        <div className="chat-menu-sub">
          {mode === 'create' ? (
            <form className="folder-create" onSubmit={submitFolder}>
              <input
                type="text"
                value={folderName}
                placeholder={tr('Folder name')}
                maxLength={60}
                aria-label={tr('New folder name')}
                autoFocus
                onChange={(event) => setFolderName(event.target.value)}
              />
              <button type="submit">{tr('Create')}</button>
            </form>
          ) : (
            <>
              {folders.map((folder) => {
                const current = chat.folderId === folder.id;
                return (
                  <button
                    className={`chat-sub-item${current ? ' current' : ''}`}
                    type="button"
                    role="menuitem"
                    key={folder.id}
                    aria-current={current ? 'true' : undefined}
                    onClick={() => onMove(folder)}
                  >
                    <span className="chat-sub-icon" aria-hidden="true">
                      <FolderIcon />
                    </span>
                    <span className="chat-sub-name">{folder.name}</span>
                    {current && (
                      <span className="chat-sub-check" aria-hidden="true">
                        <CheckIcon />
                      </span>
                    )}
                  </button>
                );
              })}
              {folders.length > 0 && <div className="chat-sub-sep" />}
              <button
                className="chat-sub-item create"
                type="button"
                role="menuitem"
                onClick={() => setMode('create')}
              >
                <span className="chat-sub-icon" aria-hidden="true">
                  <PlusIcon />
                </span>
                <span className="chat-sub-name">{tr('Create a new one…')}</span>
              </button>
            </>
          )}
        </div>
      )}
      {chat.folderId && (
        <button
          className="chat-menu-item"
          type="button"
          role="menuitem"
          onClick={onRemoveFromFolder}
        >
          <FolderMinusIcon />
          <span className="chat-menu-label">{tr('Remove from the folder')}</span>
        </button>
      )}
    </div>
  );
}

type ComposerProps = {
  value: string;
  disabled: boolean;
  error: string | null;
  textareaRef: RefObject<HTMLTextAreaElement | null>;
  attachments: DraftAttachment[];
  onChange: (value: string) => void;
  onFiles: (files: FileList | File[]) => void;
  onRemoveAttachment: (index: number) => void;
  onSend: () => void;
  hero?: boolean;
};

function Composer({
  value,
  disabled,
  error,
  textareaRef,
  attachments,
  onChange,
  onFiles,
  onRemoveAttachment,
  onSend,
  hero = false,
}: ComposerProps) {
  const fileInputRef = useRef<HTMLInputElement>(null);
  return (
    <footer className={hero ? 'composer hero' : 'composer'} id="composer">
      <div className="composer-inner">
        {attachments.length > 0 && (
          <div className="composer-attach" id="composerAttach">
            {attachments.map((draft, index) => (
              <DraftTile
                key={`${draft.file.name}-${draft.file.lastModified}-${index}`}
                draft={draft}
                onRemove={() => onRemoveAttachment(index)}
              />
            ))}
          </div>
        )}
        <label className="sr-only" htmlFor="prompt">
          {tr('Message')}
        </label>
        <div className="composer-box">
          <button
            className="attach-btn"
            type="button"
            aria-label={tr('Attach a file')}
            title={tr('Attach a file')}
            disabled={disabled}
            onClick={() => fileInputRef.current?.click()}
          >
            <AttachIcon />
          </button>
          <textarea
            ref={textareaRef}
            id="prompt"
            rows={1}
            placeholder={tr('Write a message… Shift + Enter for a new line')}
            autoComplete="off"
            value={value}
            onChange={(event) => onChange(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === 'Enter' && !event.shiftKey && !event.nativeEvent.isComposing) {
                event.preventDefault();
                onSend();
              }
            }}
          />
          <button
            className="send-btn"
            type="button"
            id="sendBtn"
            aria-label={tr('Send message')}
            disabled={disabled || (value.trim() === '' && attachments.length === 0)}
            onClick={onSend}
          >
            <SendIcon />
          </button>
        </div>
        <input
          ref={fileInputRef}
          type="file"
          multiple
          hidden
          onChange={(event) => {
            if (event.target.files !== null) onFiles(event.target.files);
            event.target.value = '';
          }}
        />
        {error !== null && (
          <p className="composer-hint" role="status">
            {error}
          </p>
        )}
      </div>
    </footer>
  );
}

function DraftTile({ draft, onRemove }: { draft: DraftAttachment; onRemove: () => void }) {
  const image = draft.file.type.startsWith('image/');
  return (
    <div className={`attach-tile${image ? '' : ' attach-tile-file'}`}>
      {image ? (
        <img className="attach-tile-img" src={draft.url} alt={draft.file.name} />
      ) : (
        <>
          <span className="attach-tile-file-ic" aria-hidden="true">
            <FileIcon />
          </span>
          <span className="attach-tile-file-name">{draft.file.name}</span>
          <span className="attach-tile-file-size">{formatBytes(draft.file.size)}</span>
        </>
      )}
      <button
        className="attach-tile-remove"
        type="button"
        aria-label={tr('Remove attachment')}
        onClick={onRemove}
      >
        <XIcon />
      </button>
    </div>
  );
}


/// The stream does not arrive as one text: thinking and tool calls are folded
/// into one assistant message. The text accumulated before tool_start is a comment
/// on the tool, so it moves into thinking.
function applyStreamEvent(prev: ChatMessage[], event: StreamEvent): ChatMessage[] {
  const next = [...prev];
  let index = next.length - 1;
  if (next[index]?.role !== 'assistant') {
    next.push({
      role: 'assistant',
      text: '',
      ts: Date.now(),
      thinking: null,
      thinkingSeconds: null,
      tools: [],
      attachments: [],
      error: null,
    });
    index = next.length - 1;
  }
  const message = next[index];
  if (message === undefined) return prev;

  if (event.type === 'delta') {
    next[index] = { ...message, text: message.text + event.text };
  } else if (event.type === 'thinking_delta') {
    next[index] = { ...message, thinking: (message.thinking ?? '') + event.text };
  } else if (event.type === 'tool_start') {
    const thinking =
      [message.thinking, message.text]
        .filter((part): part is string => part !== null && part.trim() !== '')
        .join('\n\n') || null;
    next[index] = {
      ...message,
      text: '',
      thinking,
      tools: [
        ...message.tools,
        {
          id: event.id,
          name: event.name,
          arg: event.arg,
          status: 'running',
          result: null,
          error: null,
        },
      ],
    };
  } else if (event.type === 'tool_end') {
    const value = event.result === '' ? null : event.result;
    next[index] = {
      ...message,
      tools: message.tools.map((tool) =>
        tool.id === event.id
          ? {
              ...tool,
              status: event.is_error ? 'error' : 'ok',
              result: event.is_error ? null : value,
              error: event.is_error ? (value ?? tr('error')) : null,
            }
          : tool,
      ),
    };
  }
  return next;
}

function Message({
  message,
  onImageClick,
}: {
  message: ChatMessage;
  onImageClick: (attachment: ChatAttachment) => void;
}) {
  const user = message.role === 'user';
  const tools = message.tools ?? [];
  const thinking = message.thinking ?? null;
  const attachments = message.attachments ?? [];
  return (
    <article className={user ? 'msg user' : 'msg assistant'}>
      <div className="msg-head">
        {!user && (
          <span className="msg-avatar" aria-hidden="true">
            <IcarusMark />
          </span>
        )}
        <span className="msg-name">{user ? tr('You') : 'Icarus'}</span>
        <span className="msg-time">{formatTime(message.ts)}</span>
      </div>
      {attachments.length > 0 && (
        <MessageAttachments attachments={attachments} onImageClick={onImageClick} />
      )}
      {!user && (thinking !== null || tools.length > 0) && (
        <ToolGroup thinking={thinking} thinkingSeconds={message.thinkingSeconds} tools={tools} />
      )}
      {message.text !== '' &&
        (user ? (
          <div className="msg-body">{message.text}</div>
        ) : (
          <Markdown text={message.text} />
        ))}
      {message.error && (
        <div className="msg-error" role="alert">
          {message.error}
        </div>
      )}
    </article>
  );
}

function Markdown({ text }: { text: string }) {
  const html = useMemo(() => renderMarkdown(text), [text]);
  return <div className="msg-body markdown" dangerouslySetInnerHTML={{ __html: html }} />;
}

function MessageAttachments({
  attachments,
  onImageClick,
}: {
  attachments: ChatAttachment[];
  onImageClick: (attachment: ChatAttachment) => void;
}) {
  return (
    <div className="msg-attachments">
      {attachments.map((attachment) => (
        <MessageTile
          key={attachment.id}
          attachment={attachment}
          onImageClick={onImageClick}
        />
      ))}
    </div>
  );
}

function MessageTile({
  attachment,
  onImageClick,
}: {
  attachment: ChatAttachment;
  onImageClick: (attachment: ChatAttachment) => void;
}) {
  const download = (
    <a
      className="msg-tile-download"
      href={attachment.url}
      download={attachment.name}
      aria-label={tr('Download {name}', { name: attachment.name })}
      title={tr('Download')}
      onClick={(event) => event.stopPropagation()}
      onKeyDown={(event) => event.stopPropagation()}
    >
      <DownloadIcon />
    </a>
  );
  if (attachment.kind === 'image') {
    return (
      <div
        className="msg-tile msg-tile-image"
        role="button"
        tabIndex={0}
        aria-label={tr('Open image: {name}', { name: attachment.name })}
        onClick={() => onImageClick(attachment)}
        onKeyDown={(event) => {
          if (event.key === 'Enter' || event.key === ' ') {
            event.preventDefault();
            onImageClick(attachment);
          }
        }}
      >
        <img
          className="msg-tile-img"
          src={attachment.url}
          alt={attachment.name}
          loading="lazy"
        />
        {download}
      </div>
    );
  }
  return (
    <div className="msg-tile msg-tile-file">
      <span className="msg-tile-file-ic" aria-hidden="true">
        <FileIcon />
      </span>
      <span className="msg-tile-file-name">{attachment.name}</span>
      <span className="msg-tile-file-size">{formatBytes(attachment.size)}</span>
      {download}
    </div>
  );
}

function Lightbox({
  images,
  index,
  onClose,
  onStep,
}: {
  images: ChatAttachment[];
  index: number;
  onClose: () => void;
  onStep: (step: number) => void;
}) {
  const image = images[index];
  if (image === undefined) return null;
  return (
    <div
      className="lightbox"
      id="lightbox"
      role="dialog"
      aria-modal="true"
      aria-label={tr('Image viewer')}
      onClick={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <button
        className="lightbox-btn lightbox-close"
        type="button"
        aria-label={tr('Close the viewer')}
        title={tr('Close')}
        onClick={onClose}
        autoFocus
      >
        <XIcon />
      </button>
      {images.length > 1 && (
        <button
          className="lightbox-btn lightbox-nav lightbox-prev"
          type="button"
          aria-label={tr('Previous image')}
          onClick={() => onStep(-1)}
        >
          <ChevronLeftIcon />
        </button>
      )}
      <div className="lightbox-stage">
        <img
          key={image.id}
          className="lightbox-img is-pop"
          src={image.url}
          alt={image.name}
        />
        <figcaption className="lightbox-caption">{image.name}</figcaption>
      </div>
      {images.length > 1 && (
        <button
          className="lightbox-btn lightbox-nav lightbox-next"
          type="button"
          aria-label={tr('Next image')}
          onClick={() => onStep(1)}
        >
          <ChevronRightIcon />
        </button>
      )}
      <div className="lightbox-counter" aria-live="polite">
        {index + 1} / {images.length}
      </div>
    </div>
  );
}

function ToolGroup({
  thinking,
  thinkingSeconds,
  tools,
}: {
  thinking: string | null;
  thinkingSeconds: number | null;
  tools: ChatTool[];
}) {
  const running = tools.some((tool) => tool.status === 'running');
  const entries: ChatTool[] = [];
  if (thinking !== null) {
    entries.push({
      id: 'thinking',
      name: 'thinking',
      arg: thinkingSeconds === null ? '' : tr('{count}s', { count: thinkingSeconds }),
      status: 'ok',
      result: thinking,
      error: null,
    });
  }
  entries.push(...tools);
  const count = tools.length;
  const counts = count > 0 ? trn('{count} tool', '{count} tools', count) : '';

  return (
    <details className="tool-group">
      <summary className="tool-group-head">
        <span className="tool-group-ic">
          <ReasonIcon />
        </span>
        <span className="tool-group-title">
          {running ? tr('Thinking…') : tr('Thinking')}
        </span>
        {counts !== '' && <span className="tool-group-count">{counts}</span>}
        <span className="tool-group-chev">
          <ChevronDownIcon />
        </span>
      </summary>
      <div className="tool-group-list">
        {entries.map((tool) => (
          <ToolRow key={tool.id} tool={tool} />
        ))}
      </div>
    </details>
  );
}

function ToolRow({ tool }: { tool: ChatTool }) {
  const running = tool.status === 'running';
  const failed = tool.status === 'error' || tool.error !== null;
  const hasDetail = tool.result !== null || tool.error !== null;
  return (
    <details className={`tool-call${failed ? ' is-error' : running ? '' : ' is-ok'}`}>
      <summary>
        {failed && (
          <span className="tool-call-ic is-error" aria-label={tr('Failed')}>
            <XIcon />
          </span>
        )}
        {running && (
          <span className="tool-call-ic is-running" aria-label={tr('Running')}>
            <SpinnerIcon />
          </span>
        )}
        <span className="tool-call-name">{tool.name}</span>
        <span className="tool-call-arg">{tool.arg}</span>
        {hasDetail && (
          <span className="tool-call-chev">
            <ChevronDownIcon />
          </span>
        )}
      </summary>
      {hasDetail && <div className="tool-call-body">{tool.result ?? tool.error}</div>}
    </details>
  );
}

function Typing() {
  return (
    <div className="typing" id="typing" role="status" aria-live="polite">
      <span className="msg-avatar" aria-hidden="true">
        <IcarusMark />
      </span>
      <span className="typing-label">{tr('Icarus is typing')}</span>
      <span className="dots" aria-hidden="true">
        <i />
        <i />
        <i />
      </span>
    </div>
  );
}
