import { useEffect, useMemo, useRef, useState, type DragEvent as ReactDragEvent, type RefObject } from 'react';
import {
  AttachIcon,
  ChevronDownIcon,
  ChevronLeftIcon,
  ChevronRightIcon,
  ChevronUpIcon,
  DownloadIcon,
  FileIcon,
  MenuIcon,
  PlusIcon,
  ReasonIcon,
  SendIcon,
  SpinnerIcon,
  XIcon,
} from './Icons';
import { IcarusDefs, IcarusMark } from './Logo';
import { renderMarkdown } from './markdown';
import {
  createChat,
  getChat,
  listChats,
  markChatRead,
  streamMessage,
  uploadAttachments,
  type ChatAttachment,
  type ChatMessage,
  type ChatSummary,
  type ChatTool,
  type StreamEvent,
} from './api';

const SUGGESTIONS = [
  {
    title: 'Собери палитру для тёплой тёмной темы',
    sub: 'Тёмный фон и один акцент',
  },
  {
    title: 'Предложи минимальный набор компонентов',
    sub: 'Для интерфейса чата',
  },
  {
    title: 'Как описать голос Icarus',
    sub: 'Тон, лексика и примеры',
  },
];

/// Заголовок «Недавних» — те же 34 знака и многоточие, что в прототипе.
function makeTitle(text: string): string {
  let clean = text.replace(/\s+/g, ' ').trim();
  if (clean.length > 34) clean = clean.slice(0, 34).replace(/[\s,.:;!?—-]+$/, '') + '…';
  return clean || 'Новый чат';
}

function formatTime(ts: number): string {
  return new Date(ts).toLocaleTimeString('ru-RU', { hour: '2-digit', minute: '2-digit' });
}

function messageOf(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause);
}

function formatBytes(bytes: number): string {
  if (!bytes) return '0 Б';
  const units = ['Б', 'КБ', 'МБ', 'ГБ'];
  let value = bytes;
  let index = 0;
  while (value >= 1024 && index < units.length - 1) {
    value /= 1024;
    index += 1;
  }
  return `${index === 0 ? String(value) : value.toFixed(value < 10 ? 1 : 0)} ${units[index]}`;
}

type DraftAttachment = { file: File; url: string };
type LightboxState = { images: ChatAttachment[]; index: number };

export default function App() {
  const [chats, setChats] = useState<ChatSummary[]>([]);
  const [activeId, setActiveId] = useState<string | null>(null);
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

  const activeRef = useRef<string | null>(null);
  const loadRef = useRef(0);
  const threadRef = useRef<HTMLElement>(null);
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const draftsRef = useRef<DraftAttachment[]>([]);

  const empty = messages.length === 0;
  const sending = pendingChatId !== null;
  const busy = sending || uploading;
  const typing = pendingChatId !== null && pendingChatId === activeId;
  const anyWorking = chats.some((chat) => chat.working);

  useEffect(() => {
    let cancelled = false;
    const request = ++loadRef.current;
    (async () => {
      try {
        const list = await listChats();
        if (cancelled) return;
        setChats(list);
        if (list[0] === undefined) return;
        const chat = await getChat(list[0].id);
        if (cancelled || request !== loadRef.current) return;
        activeRef.current = chat.id;
        setActiveId(chat.id);
        setMessages(chat.messages);
        if (list[0].unread) {
          void markChatRead(chat.id).catch(() => undefined);
          setChats((prev) =>
            prev.map((item) => (item.id === chat.id ? { ...item, unread: false } : item)),
          );
        }
      } catch (cause) {
        if (!cancelled) setError(messageOf(cause));
      }
    })();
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

  // Пока pi работает, раз в три секунды обновляем статусы; заодно снимаем
  // непрочитанное с открытого чата, если ответ пришёл, пока мы на нём.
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
          // Следующий тик попробует снова.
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

  async function openChat(id: string) {
    const request = ++loadRef.current;
    const wasUnread = chats.find((item) => item.id === id)?.unread ?? false;
    try {
      const chat = await getChat(id);
      if (request !== loadRef.current) return;
      activeRef.current = chat.id;
      setActiveId(chat.id);
      setMessages(chat.messages);
      setChats((prev) =>
        prev.map((item) =>
          item.id === chat.id ? { ...item, title: chat.title, unread: false } : item,
        ),
      );
      if (wasUnread) void markChatRead(chat.id).catch(() => undefined);
      setError(null);
      setDrawer(false);
    } catch (cause) {
      if (request === loadRef.current) setError(messageOf(cause));
    }
  }

  function newChat() {
    loadRef.current += 1;
    activeRef.current = null;
    setActiveId(null);
    setMessages([]);
    setDraft('');
    for (const draft of drafts) URL.revokeObjectURL(draft.url);
    setDrafts([]);
    setError(null);
    setDrawer(false);
    requestAnimationFrame(() => textareaRef.current?.focus());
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
        const title = makeTitle(text || drafts[0]?.file.name || 'Вложение');
        const chat = await createChat(title);
        chatId = chat.id;
        activeRef.current = chat.id;
        setActiveId(chat.id);
        setChats((prev) => [chat, ...prev]);
        setMessages([]);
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
        },
      ]);
      setChats((prev) =>
        prev.map((chat) => (chat.id === id ? { ...chat, working: true, unread: false } : chat)),
      );
      setPendingChatId(id);
      requestAnimationFrame(() => textareaRef.current?.focus());

      let finished = false;
      try {
        await streamMessage(id, text, uploaded.map((attachment) => attachment.id), (event) => {
          if (activeRef.current !== id) return;
          setMessages((prev) => applyStreamEvent(prev, event));
        });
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
          if (activeRef.current === id) setMessages(chat.messages);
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

  const appClass = ['app', collapsed ? 'nav-collapsed' : '', drawer ? 'drawer-open' : '']
    .filter(Boolean)
    .join(' ');

  return (
    <>
      <IcarusDefs />
      <div className={appClass} id="app">
        {drawer && <div className="scrim" onClick={() => setDrawer(false)} />}

        <aside className="sidebar" id="sidebar" aria-label="Боковая панель">
          <div className="sidebar-head">
            <button
              className="brand"
              type="button"
              id="brandBtn"
              aria-label="Icarus — новый чат"
              onClick={newChat}
            >
              <IcarusMark />
              <span className="brand-name">Icarus</span>
            </button>
            <button
              className="icon-btn"
              type="button"
              id="collapseBtn"
              aria-label="Свернуть панель"
              onClick={() => (mobile ? setDrawer(false) : setCollapsed(true))}
            >
              <ChevronLeftIcon />
            </button>
          </div>

          <button className="new-chat" type="button" id="newChatBtn" onClick={newChat}>
            <PlusIcon />
            Новый чат
          </button>

          <nav className="chat-nav" id="chatNav" aria-label="История чатов">
            {chats.length > 0 && <div className="chat-group-label">Недавние</div>}
            {chats.map((chat) => (
              <div className="chat-row" key={chat.id} data-chat-id={chat.id}>
                <button
                  className={`chat-item${chat.id === activeId ? ' active' : ''}`}
                  type="button"
                  aria-current={chat.id === activeId ? 'page' : undefined}
                  onClick={() => void openChat(chat.id)}
                >
                  <span className="chat-lead" aria-hidden="true">
                    <span
                      className={`chat-dot${
                        chat.working
                          ? ' is-working'
                          : chat.unread && chat.id !== activeId
                            ? ' is-unread'
                            : ''
                      }`}
                    />
                  </span>
                  <span className="chat-name od-truncate">{chat.title}</span>
                </button>
              </div>
            ))}
          </nav>

          <div className="sidebar-foot">
            <button
              className="account"
              type="button"
              id="profileBtn"
              aria-haspopup="menu"
              aria-expanded="false"
              aria-controls="profileMenu"
            >
              <span className="avatar" aria-hidden="true">
                В
              </span>
              <span className="account-text">
                <span className="account-name">Вы</span>
                <span className="account-meta">Локальный профиль</span>
              </span>
              <ChevronUpIcon />
            </button>
          </div>
        </aside>

        <main className="main" id="main">
          <button
            className="menu-btn"
            type="button"
            id="menuBtn"
            aria-label="Открыть панель чатов"
            aria-controls="sidebar"
            aria-expanded={mobile ? drawer : !collapsed}
            onClick={() => (mobile ? setDrawer((open) => !open) : setCollapsed(false))}
          >
            <MenuIcon />
          </button>

          <div className="workspace" id="workspace">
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
                    <span>Отпустите файлы, чтобы прикрепить</span>
                  </div>
                </div>
              )}
              <section className="thread" id="thread" aria-label="Диалог" ref={threadRef}>
                <div className="thread-inner">
                  {empty ? (
                    <div className="welcome" id="welcome">
                      <div className="welcome-mark">
                        <IcarusMark />
                      </div>
                      <h2>Чем помочь сегодня?</h2>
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
                        {SUGGESTIONS.map((suggestion, index) => (
                          <button
                            className="suggestion"
                            type="button"
                            key={suggestion.title}
                            onClick={() => void send(suggestion.title)}
                          >
                            <span className="sug-num">{String(index + 1).padStart(2, '0')}</span>
                            <span className="sug-title">{suggestion.title}</span>
                            <span className="sug-sub">{suggestion.sub}</span>
                          </button>
                        ))}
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

              {!empty && (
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
          Сообщение
        </label>
        <div className="composer-box">
          <button
            className="attach-btn"
            type="button"
            aria-label="Прикрепить файл"
            title="Прикрепить файл"
            disabled={disabled}
            onClick={() => fileInputRef.current?.click()}
          >
            <AttachIcon />
          </button>
          <textarea
            ref={textareaRef}
            id="prompt"
            rows={1}
            placeholder="Напишите сообщение… Shift + Enter — новая строка"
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
            aria-label="Отправить сообщение"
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
        aria-label="Убрать вложение"
        onClick={onRemove}
      >
        <XIcon />
      </button>
    </div>
  );
}


/// Стрим приходит не одним текстом: thinking и вызовы инструментов складываются
/// в одну реплику ассистента. Текст, накопленный до tool_start, — комментарий
/// к инструменту, поэтому уезжает в thinking.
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
              error: event.is_error ? (value ?? 'ошибка') : null,
            }
          : tool,
      ),
    };
  }
  return next;
}

function plural(count: number, one: string, few: string, many: string): string {
  const mod10 = count % 10;
  const mod100 = count % 100;
  if (mod10 === 1 && mod100 !== 11) return one;
  if (mod10 >= 2 && mod10 <= 4 && (mod100 < 10 || mod100 >= 20)) return few;
  return many;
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
        <span className="msg-name">{user ? 'Вы' : 'Icarus'}</span>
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
      aria-label={`Скачать ${attachment.name}`}
      title="Скачать"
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
        aria-label={`Открыть изображение: ${attachment.name}`}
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
      aria-label="Просмотр изображения"
      onClick={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <button
        className="lightbox-btn lightbox-close"
        type="button"
        aria-label="Закрыть просмотр"
        title="Закрыть"
        onClick={onClose}
        autoFocus
      >
        <XIcon />
      </button>
      {images.length > 1 && (
        <button
          className="lightbox-btn lightbox-nav lightbox-prev"
          type="button"
          aria-label="Предыдущее изображение"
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
          aria-label="Следующее изображение"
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
      arg: thinkingSeconds === null ? '' : `${thinkingSeconds} с`,
      status: 'ok',
      result: thinking,
      error: null,
    });
  }
  entries.push(...tools);
  const count = tools.length;
  const counts =
    count > 0 ? `${count} ${plural(count, 'инструмент', 'инструмента', 'инструментов')}` : '';

  return (
    <details className="tool-group">
      <summary className="tool-group-head">
        <span className="tool-group-ic">
          <ReasonIcon />
        </span>
        <span className="tool-group-title">{running ? 'Размышляю…' : 'Размышляю'}</span>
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
          <span className="tool-call-ic is-error" aria-label="Ошибка">
            <XIcon />
          </span>
        )}
        {running && (
          <span className="tool-call-ic is-running" aria-label="Выполняется">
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
      <span className="typing-label">Icarus печатает</span>
      <span className="dots" aria-hidden="true">
        <i />
        <i />
        <i />
      </span>
    </div>
  );
}
