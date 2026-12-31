/**
 * What waits in the queue is sealed for each device, so that nobody can read it in the storage of
 * Cloudflare. Everything here is done by the runtime and not by JavaScript: a request of the free
 * plan has very little time.
 *
 * `crates/core-relay` opens what is sealed here. Both follow this:
 *
 *     content = length of head (u32, big endian) | head (JSON, UTF-8) | bytes of the file
 *     about   = relay id (16) | message id (16) | created_at_ms (u64, big endian)
 *     data    = AES-256-GCM(one-time key, content, additional data = about)
 *     shared  = X25519(one-time private key, public key of the device)
 *     wrap    = HKDF-SHA-256(shared, salt = one-time public key | public key of the device, info = INFO)
 *     key     = AES-256-GCM(wrap, one-time key, additional data = about)
 *
 * The nonce is always zero: each of the keys encrypts a single thing.
 */
const INFO = new TextEncoder().encode('transferencia-local/relay/1');
const NONCE = new Uint8Array(12);

export interface About {
  relayId: Uint8Array;
  msgId: Uint8Array;
  createdAt: number;
}

export interface Sealed {
  /** One-time public key. */
  epk: Uint8Array;
  data: ArrayBuffer;
  /** The key of `data` for each device, in the order in which they were given. */
  keys: ArrayBuffer[];
}

export type Head =
  | { kind: 'text'; label: string; text: string }
  | { kind: 'file'; label: string; name: string; comment?: string };

function join(...parts: Uint8Array[]): Uint8Array {
  const all = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let at = 0;
  for (const part of parts) {
    all.set(part, at);
    at += part.length;
  }
  return all;
}

export function withHead(head: object, content: Uint8Array = new Uint8Array()): Uint8Array {
  const text = new TextEncoder().encode(JSON.stringify(head));
  const length = new Uint8Array(4);
  new DataView(length.buffer).setUint32(0, text.length);
  return join(length, text, content);
}

function aboutBytes({ relayId, msgId, createdAt }: About): Uint8Array {
  const at = new Uint8Array(8);
  new DataView(at.buffer).setBigUint64(0, BigInt(createdAt));
  return join(relayId, msgId, at);
}

const newPair = () => crypto.subtle.generateKey({ name: 'X25519' }, false, ['deriveBits']) as Promise<CryptoKeyPair>;
const rawKey = async (key: CryptoKey) => new Uint8Array((await crypto.subtle.exportKey('raw', key)) as ArrayBuffer);
const aes = (key: ArrayBuffer | Uint8Array) => crypto.subtle.importKey('raw', key, 'AES-GCM', false, ['encrypt']);

async function wrapFor(device: Uint8Array, pair: CryptoKeyPair, epk: Uint8Array): Promise<CryptoKey> {
  const theirs = await crypto.subtle.importKey('raw', device, { name: 'X25519' }, false, []);
  // `public` is spelled this way only in the types.
  const algorithm = { name: 'X25519', public: theirs } as unknown as SubtleCryptoDeriveKeyAlgorithm;
  const shared = await crypto.subtle.deriveBits(algorithm, pair.privateKey, 256);
  const source = await crypto.subtle.importKey('raw', shared, 'HKDF', false, ['deriveBits']);
  return aes(
    await crypto.subtle.deriveBits({ name: 'HKDF', hash: 'SHA-256', salt: join(epk, device), info: INFO }, source, 256),
  );
}

/** Whether something can be sealed for that key: some are valid in form and useless. */
export async function isUsableKey(device: Uint8Array): Promise<boolean> {
  if (device.length !== 32) return false;
  try {
    const pair = await newPair();
    await wrapFor(device, pair, await rawKey(pair.publicKey));
    return true;
  } catch {
    return false;
  }
}

export async function seal(content: Uint8Array, about: About, devices: Uint8Array[]): Promise<Sealed> {
  const additionalData = aboutBytes(about);
  const encrypt = (key: CryptoKey, what: Uint8Array) =>
    crypto.subtle.encrypt({ name: 'AES-GCM', iv: NONCE, additionalData }, key, what);
  const once = crypto.getRandomValues(new Uint8Array(32));
  const pair = await newPair();
  const epk = await rawKey(pair.publicKey);
  const [data, ...keys] = await Promise.all([
    aes(once).then((key) => encrypt(key, content)),
    ...devices.map(async (device) => encrypt(await wrapFor(device, pair, epk), once)),
  ]);
  return { epk, data: data!, keys };
}
