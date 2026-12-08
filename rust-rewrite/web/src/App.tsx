import { useEffect, useMemo, useRef, useState, type RefObject } from 'react';
import {
  ChevronDownIcon,
  ChevronLeftIcon,
  ChevronUpIcon,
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
  streamMessage,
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

export default function App() {
  const [chats, setChats] = useState<ChatSummary[]>([]);
  const [activeId, setActiveId] = useState<string | null>(null);
  const [messages, setMessages] = useState<ChatMessage[]>([]);
  const [draft, setDraft] = useState('');
  const [pendingChatId, setPendingChatId] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [collapsed, setCollapsed] = useState(false);
  const [drawer, setDrawer] = useState(false);
  const [mobile, setMobile] = useState(false);

  const activeRef = useRef<string | null>(null);
  const loadRef = useRef(0);
  const threadRef = useRef<HTMLElement>(null);
  const textareaRef = useRef<HTMLTextAreaElement>(null);

  const empty = messages.length === 0;
  const sending = pendingChatId !== null;
  const typing = pendingChatId !== null && pendingChatId === activeId;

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

  async function openChat(id: string) {
    const request = ++loadRef.current;
    try {
      const chat = await getChat(id);
      if (request !== loadRef.current) return;
      activeRef.current = chat.id;
      setActiveId(chat.id);
      setMessages(chat.messages);
      setChats((prev) =>
        prev.map((item) => (item.id === chat.id ? { ...item, title: chat.title } : item)),
      );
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
    setError(null);
    setDrawer(false);
    requestAnimationFrame(() => textareaRef.current?.focus());
  }

  async function send(raw?: string) {
    const text = (raw ?? draft).trim();
    if (text === '' || sending) return;

    let chatId = activeId;
    setError(null);
    try {
      if (chatId === null) {
        const chat = await createChat(makeTitle(text));
        chatId = chat.id;
        activeRef.current = chat.id;
        setActiveId(chat.id);
        setChats((prev) => [chat, ...prev]);
        setMessages([]);
      }
      const id: string = chatId;
      setMessages((prev) => [
        ...prev,
        { role: 'user', text, ts: Date.now(), thinking: null, thinkingSeconds: null, tools: [] },
      ]);
      setDraft('');
      setPendingChatId(id);
      requestAnimationFrame(() => textareaRef.current?.focus());

      let finished = false;
      try {
        await streamMessage(id, text, (event) => {
          if (activeRef.current !== id) return;
          setMessages((prev) => applyStreamEvent(prev, event));
        });
        finished = true;
      } catch (cause) {
        setError(messageOf(cause));
      }
      setPendingChatId((prev) => (prev === id ? null : prev));

      if (finished) {
        setChats(await listChats());
        if (activeRef.current === id) {
          const chat = await getChat(id);
          if (activeRef.current === id) setMessages(chat.messages);
        }
      }
    } catch (cause) {
      setError(messageOf(cause));
      setPendingChatId(null);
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
                    <span className="chat-dot" />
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
            <div className="chat-col" id="chatCol">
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
                          disabled={sending}
                          error={error}
                          textareaRef={textareaRef}
                          onChange={setDraft}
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
                          <Message key={index} message={message} />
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
                  disabled={sending}
                  error={error}
                  textareaRef={textareaRef}
                  onChange={setDraft}
                  onSend={() => void send()}
                />
              )}
            </div>
          </div>
        </main>
      </div>
    </>
  );
}

type ComposerProps = {
  value: string;
  disabled: boolean;
  error: string | null;
  textareaRef: RefObject<HTMLTextAreaElement | null>;
  onChange: (value: string) => void;
  onSend: () => void;
  hero?: boolean;
};

function Composer({
  value,
  disabled,
  error,
  textareaRef,
  onChange,
  onSend,
  hero = false,
}: ComposerProps) {
  return (
    <footer className={hero ? 'composer hero' : 'composer'} id="composer">
      <div className="composer-inner">
        <label className="sr-only" htmlFor="prompt">
          Сообщение
        </label>
        <div className="composer-box">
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
            disabled={disabled || value.trim() === ''}
            onClick={onSend}
          >
            <SendIcon />
          </button>
        </div>
        {error !== null && (
          <p className="composer-hint" role="status">
            {error}
          </p>
        )}
      </div>
    </footer>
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

function Message({ message }: { message: ChatMessage }) {
  const user = message.role === 'user';
  const tools = message.tools ?? [];
  const thinking = message.thinking ?? null;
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
