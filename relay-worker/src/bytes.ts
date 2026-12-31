/** Newer than the types. Both are done by the runtime, without going byte by byte. */
type Native = Uint8Array & { toBase64(): string; toHex(): string };
const Bytes = Uint8Array as unknown as {
  fromBase64(text: string, options: { lastChunkHandling: 'strict' }): Uint8Array;
};

export const toBase64 = (bytes: ArrayBuffer | Uint8Array) => (new Uint8Array(bytes) as Native).toBase64();
export const toHex = (bytes: ArrayBuffer | Uint8Array) => (new Uint8Array(bytes) as Native).toHex();

/** `null` if it is not base64. */
export function fromBase64(text: string): Uint8Array | null {
  try {
    return Bytes.fromBase64(text, { lastChunkHandling: 'strict' });
  } catch {
    return null;
  }
}

export const randomHex = (bytes: number) => toHex(crypto.getRandomValues(new Uint8Array(bytes)));

/** Ordered by time, like the ones that the apps make. */
export function newMessageId(now: number): Uint8Array {
  const id = crypto.getRandomValues(new Uint8Array(16));
  const view = new DataView(id.buffer);
  view.setUint32(0, Math.floor(now / 0x10000));
  view.setUint16(4, now % 0x10000);
  id[6] = (id[6]! & 0x0f) | 0x70;
  id[8] = (id[8]! & 0x3f) | 0x80;
  return id;
}

export function toUuid(id: Uint8Array): string {
  return toHex(id).replace(/^(.{8})(.{4})(.{4})(.{4})(.{12})$/, '$1-$2-$3-$4-$5');
}
