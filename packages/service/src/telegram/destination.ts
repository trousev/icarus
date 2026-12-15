// Where the bot writes when it starts the conversation itself: the person's private chat.
//
// In Telegram the person always speaks first: the bot answers in a chat it has already
// received a message from, and the topic is created by the client. A scheduled task starts
// in the panel, where there is nobody to wait for — and the bot needs an address in advance.
// So it remembers the private chat it was written to at least once. In a private chat the
// number never changes, and that is all that's needed: create a topic there and send.
//
// We store it in the person's own file rather than in config.yaml: this is not a setting
// someone edits by hand, but what the bot learned — and it must survive a service restart.
// Only private chats go here: in a group the bot is a guest, and the group's number would
// send a task run into someone else's conversation.
import fs from 'node:fs';
import path from 'node:path';
import { userPaths, type IcarusConfig, type UserConfig } from '../config.ts';
import { log } from '../log.ts';

type TelegramChatFile = { chatId: number };

function chatFile(config: IcarusConfig, user: UserConfig): string {
  return userPaths(config, user).telegramChat;
}

/** The person's private chat with the bot; null — they never wrote there. */
export function privateChatOf(config: IcarusConfig, user: UserConfig): number | null {
  try {
    const parsed = JSON.parse(fs.readFileSync(chatFile(config, user), 'utf8')) as Partial<TelegramChatFile>;
    const chatId = Number(parsed.chatId);
    return Number.isInteger(chatId) && chatId !== 0 ? chatId : null;
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code !== 'ENOENT') {
      log.warn('телеграм: приватный чат не прочитался', { user: user.id, error: String(error) });
    }
    return null;
  }
}

/**
 * Remembering the private chat. Called by the bot on an incoming message — writes only a
 * change: otherwise every message in the chat would touch the file for nothing.
 */
export function rememberPrivateChat(config: IcarusConfig, user: UserConfig, chatId: number): void {
  if (!Number.isInteger(chatId) || chatId === 0) return;
  if (privateChatOf(config, user) === chatId) return;
  const file = chatFile(config, user);
  try {
    fs.mkdirSync(path.dirname(file), { recursive: true });
    fs.writeFileSync(file, `${JSON.stringify({ chatId } satisfies TelegramChatFile, null, 2)}\n`, { mode: 0o600 });
  } catch (error) {
    // Not a reason to drop the message: the person waits for an answer, and the address is
    // needed only by a proactive write.
    log.warn('телеграм: приватный чат не запомнился', { user: user.id, error: String(error) });
  }
}
