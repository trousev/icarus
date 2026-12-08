/// Panel texts in Russian. Keys are flat — `t('nav.newChat')` — and take `{name}` parameters.
///
/// Plurals use CLDR forms (`one`/`few`/`many`/`other`) picked by `Intl.PluralRules` for the
/// language. A translation is a sibling file with the same key set.
export const ru = {
  'app.title': 'Icarus — чат',

  'nav.label': 'Боковая панель',
  'nav.brand': 'Icarus — новый чат',
  'nav.collapse': 'Свернуть панель',
  'nav.newChat': 'Новый чат',
  'nav.history': 'История чатов',
  'nav.recent': 'Недавние',
  'nav.pinned': 'Закреплённые',
  'nav.open': 'Открыть панель чатов',

  'account.you': 'Вы',
  'account.local': 'Локальный профиль',

  'welcome.title': 'Чем помочь сегодня?',
  'welcome.palette': 'Собери палитру для тёплой тёмной темы',
  'welcome.paletteHint': 'Тёмный фон и один акцент',
  'welcome.components': 'Предложи минимальный набор компонентов',
  'welcome.componentsHint': 'Для интерфейса чата',
  'welcome.voice': 'Как описать голос Icarus',
  'welcome.voiceHint': 'Тон, лексика и примеры',

  'thread.label': 'Диалог',
  'message.typing': 'Icarus печатает',

  'composer.label': 'Сообщение',
  'composer.placeholder': 'Напишите сообщение… Shift + Enter — новая строка',
  'composer.attach': 'Прикрепить файл',
  'composer.send': 'Отправить сообщение',
  'composer.remove': 'Убрать вложение',
  'composer.drop': 'Отпустите файлы, чтобы прикрепить',

  'chat.untitled': 'Новый чат',
  'chat.attachment': 'Вложение',
  'chat.actions': 'Действия с чатом: {name}',
  'chat.pin': 'Закрепить',
  'chat.unpin': 'Открепить',
  'chat.rename': 'Переименовать',
  'chat.renameLabel': 'Новое название',
  'chat.renameSubmit': 'Сохранить',

  'folder.empty': 'Папка пуста',
  'folder.move': 'Переместить в папку',
  'folder.remove': 'Убрать из папки',
  'folder.name': 'Название папки',
  'folder.nameLabel': 'Название новой папки',
  'folder.create': 'Создать новую…',
  'folder.createSubmit': 'Создать',

  'tool.group': 'Размышляю',
  'tool.groupActive': 'Размышляю…',
  'tool.seconds': '{count} с',
  'tool.count': {
    one: '{count} инструмент',
    few: '{count} инструмента',
    many: '{count} инструментов',
  },
  'tool.error': 'ошибка',
  'tool.failed': 'Ошибка',
  'tool.running': 'Выполняется',

  'attach.download': 'Скачать',
  'attach.downloadNamed': 'Скачать {name}',
  'attach.openImage': 'Открыть изображение: {name}',

  'lightbox.title': 'Просмотр изображения',
  'lightbox.close': 'Закрыть',
  'lightbox.closeLabel': 'Закрыть просмотр',
  'lightbox.prev': 'Предыдущее изображение',
  'lightbox.next': 'Следующее изображение',

  'bytes.b': 'Б',
  'bytes.kb': 'КБ',
  'bytes.mb': 'МБ',
  'bytes.gb': 'ГБ',

  'error.noStream': 'сервер не отдал поток ответа',
} as const;
