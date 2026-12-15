// Entry for the tools that live inside the container: the search router and the Telegram write.
//
// The pi container goes to the service over the docker network, where no token is needed.
// The service port, however, may end up exposed by accident — so from an external address the
// token is still asked for: a leaked port must not turn into free access to the person's
// providers or to their Telegram.
import type { IncomingMessage } from 'node:http';
import type { IcarusConfig } from '../config.ts';

/** The token from the Authorization header: an empty string means "none was given". */
export function bearer(req: IncomingMessage): string {
  const header = req.headers.authorization;
  if (typeof header !== 'string') return '';
  // No ambiguity between the two repetitions: a header of many spaces cannot make the
  // matcher backtrack (the old (.+) could match them as well as \s+ did).
  const match = /^Bearer\s+(\S+)$/i.exec(header.trim());
  return match?.[1] ?? '';
}

/**
 * A private address: loopback, docker network, or home LAN.
 *
 * The token is not needed while the request comes from inside — the pi container goes to
 * the service over the docker network. But the service port may accidentally end up exposed,
 * so from a public address we still ask for the token.
 */
export function isInternalAddress(address: string | undefined): boolean {
  if (address === undefined || address === '') return false;
  // Node serves IPv4 over IPv6 as ::ffff:172.18.0.2 — we strip the prefix.
  const value = address.startsWith('::ffff:') ? address.slice('::ffff:'.length) : address;
  const lower = value.toLowerCase();
  if (lower === '::1') return true;
  // fc00::/7 (unique local) and fe80::/10 (link-local).
  if (/^f[cd][0-9a-f]{2}:/.test(lower)) return true;
  if (/^fe[89ab][0-9a-f]:/.test(lower)) return true;

  const octets = value.split('.').map((part) => Number(part));
  if (octets.length !== 4 || octets.some((part) => !Number.isInteger(part) || part < 0 || part > 255)) return false;
  const [first, second] = octets as [number, number, number, number];
  if (first === 127 || first === 10) return true;
  if (first === 192 && second === 168) return true;
  if (first === 172 && second >= 16 && second <= 31) return true;
  if (first === 169 && second === 254) return true;
  return false;
}

/** Result: empty — allow, a string — reason for denial. */
export function authorizeInternal(req: IncomingMessage, config: IcarusConfig): string | null {
  const token = bearer(req);
  if (token !== '') return token === config.apiKey ? null : 'неверный токен';
  return isInternalAddress(req.socket.remoteAddress) ? null : 'нужен токен: запрос пришёл не из внутренней сети';
}
