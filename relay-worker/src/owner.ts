import { relayOf, type Env } from './env';

/** Short keys could be guessed from the internet. */
export const MIN_KEY_LENGTH = 24;

export type KeyCheck = 'ok' | 'wrong' | 'wait' | 'not_configured';

/** Compare the key without revealing by its timing how much of it is right. */
export async function checkOwnerKey(env: Env, given: string, ip: string): Promise<KeyCheck> {
  const expected = env.OWNER_KEY?.trim() ?? '';
  // Without accents or spaces, because the PC sends it in a header.
  if (expected.length < MIN_KEY_LENGTH || !/^[\x21-\x7e]+$/.test(expected)) return 'not_configured';
  const relay = relayOf(env);
  const source = networkOf(ip);
  // Counted before comparing, so that attempts sent at once do not slip through.
  if (!(await relay.startKeyAttempt(source))) return 'wait';
  if (!(await sameText(given.trim(), expected))) return 'wrong';
  await relay.clearKeyAttempts(source);
  return 'ok';
}

export async function sha256(text: string): Promise<ArrayBuffer> {
  return crypto.subtle.digest('SHA-256', new TextEncoder().encode(text));
}

export async function sha256Hex(text: string): Promise<string> {
  return [...new Uint8Array(await sha256(text))].map((b) => b.toString(16).padStart(2, '0')).join('');
}

async function sameText(a: string, b: string): Promise<boolean> {
  return crypto.subtle.timingSafeEqual(await sha256(a), await sha256(b));
}

/** A home has a whole /64 of IPv6 addresses: they count as one. */
export function networkOf(ip: string): string {
  if (!ip.includes(':')) return ip;
  const [head = '', tail = ''] = ip.split('::');
  const left = head ? head.split(':') : [];
  const right = tail ? tail.split(':') : [];
  const zeros = ip.includes('::') ? Array(Math.max(0, 8 - left.length - right.length)).fill('0') : [];
  return [...left, ...zeros, ...right].slice(0, 4).join(':');
}
