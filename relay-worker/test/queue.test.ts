import { describe, expect, it } from 'vitest';
import { fromBase64, toBase64, toHex } from '../src/bytes';
import { KEEP_FOR } from '../src/queue';
import type { Relay } from '../src/relay';
import { isUsableKey, seal, withHead } from '../src/seal';
import vector from '../../testdata/relay_seal.json';
import { connectPc, dial, inRelay, type Json, KEY, Line, link, track, use } from './helpers';

const X25519 = { name: 'X25519' };
const raw = async (key: CryptoKey) => new Uint8Array((await crypto.subtle.exportKey('raw', key)) as ArrayBuffer);
const join = (...parts: Uint8Array[]) => new Uint8Array(parts.flatMap((p) => [...p]));
const fromHex = (text: string) => Uint8Array.from(text.match(/../g)!, (b) => parseInt(b, 16));

/** Written apart from `seal.ts`, following only what its comment says. */
async function unseal(item: Json, relayId: string, pair: { privateKey: CryptoKey; publicKey: Uint8Array }) {
  const epk = fromBase64(item.epk)!;
  const at = new Uint8Array(8);
  new DataView(at.buffer).setBigUint64(0, BigInt(item.created_at_ms));
  const additionalData = join(fromHex(relayId), fromHex(item.msg_id), at);
  const open = async (key: ArrayBuffer, what: ArrayBuffer | Uint8Array) =>
    crypto.subtle.decrypt(
      { name: 'AES-GCM', iv: new Uint8Array(12), additionalData },
      await crypto.subtle.importKey('raw', key, 'AES-GCM', false, ['decrypt']),
      what,
    );
  const theirs = await crypto.subtle.importKey('raw', epk, X25519, false, []);
  const shared = await crypto.subtle.deriveBits({ ...X25519, public: theirs } as never, pair.privateKey, 256);
  const wrap = await crypto.subtle.deriveBits(
    {
      name: 'HKDF', hash: 'SHA-256', salt: join(epk, pair.publicKey),
      info: new TextEncoder().encode('transferencia-local/relay/1'),
    },
    await crypto.subtle.importKey('raw', shared, 'HKDF', false, ['deriveBits']),
    256,
  );
  const content = new Uint8Array(await open(await open(wrap, fromBase64(item.key)!), item.data));
  const length = new DataView(content.buffer).getUint32(0);
  return { head: JSON.parse(new TextDecoder().decode(content.slice(4, 4 + length))), file: content.slice(4 + length) };
}

/** A device of v0.8 that keeps its key and its history between connections. */
class Device {
  line!: Line;
  token = '';
  id = '';
  relayId = '';
  have = 0;
  /** What it got, by its number. `null` is an empty mark. */
  readonly history = new Map<number, Json | null>();
  private pair!: CryptoKeyPair;

  constructor(readonly name: string) {}

  async connect(authorization = `Bearer ${this.token}`, except: number[] = []): Promise<this> {
    this.pair ??= (await crypto.subtle.generateKey(X25519, false, ['deriveBits'])) as CryptoKeyPair;
    const response = await dial(authorization, { 'x-relay-protocol': '2' });
    expect(response.status).toBe(101);
    this.line = track(new Line(response.webSocket!));
    if (!authorization.startsWith('Bearer')) this.token = (await this.line.next('paired')).token;
    const welcome = await this.line.next('welcome');
    [this.relayId, this.id] = [welcome.relay_id, welcome.device_id];
    await this.hello(except);
    await until(() => inRelay((s) => s.getWebSockets(this.id).some((w) => w.readyState === 1 && w.deserializeAttachment().cursor !== undefined)));
    return this;
  }

  async hello(except: number[] = []) {
    this.line.say({ type: 'hello', name: this.name, public_key: toBase64(await raw(this.pair.publicKey)), have: this.have, except });
  }

  async newKey() {
    this.pair = (await crypto.subtle.generateKey(X25519, false, ['deriveBits'])) as CryptoKeyPair;
  }

  async receive(): Promise<Json> {
    const item = await this.line.next('item');
    const opened = await unseal(item, this.relayId, {
      privateKey: this.pair.privateKey,
      publicKey: await raw(this.pair.publicKey),
    });
    return { ...item, ...opened };
  }

  /** Get one, note it without leaving gaps and confirm it. */
  async take(): Promise<Json> {
    const item = await this.receive();
    if (item.seq > this.have) expect(item.seq).toBe(this.have + 1);
    this.history.set(item.seq, item);
    this.have = Math.max(this.have, item.seq);
    this.line.say({ type: 'ack', seq: item.seq });
    return item;
  }

  async takeMarks(): Promise<number[]> {
    const { items } = await this.line.next('marks');
    for (const { seq } of items) {
      expect(seq).toBe(this.have + 1);
      this.history.set(seq, null);
      this.have = seq;
    }
    this.line.say({ type: 'ack', seq: this.have });
    return items.map((i: Json) => i.seq);
  }

  async leave() {
    this.line.socket.close(1000);
    await until(() => inRelay((s) => !s.getWebSockets(this.id).some((w) => w.readyState === 1)));
  }
}

async function until(ready: () => Promise<boolean>) {
  for (let i = 0; i < 200; i++) {
    if (await ready()) return;
    await new Promise((resolve) => setTimeout(resolve, 10));
  }
  throw new Error('it never happened');
}

const newPc = () => new Device('PC de Nico').connect(`Owner ${KEY}`);

async function codeFrom(pc: Device): Promise<string> {
  pc.line.say({ type: 'new_code' });
  return (await pc.line.next('code')).code;
}

async function newAndroid(pc: Device): Promise<Device> {
  return new Device('Samsung').connect(`Code ${await codeFrom(pc)}`);
}

const rows = (query: string, ...args: unknown[]) => inRelay((s) => s.storage.sql.exec(query, ...args).toArray());
const count = async (table: string) => (await rows(`SELECT COUNT(*) AS n FROM ${table}`))[0]!.n;
const send = async (access: string, texto: string) => {
  const result = await use(access, 'enviar_mensaje', { texto });
  expect(result.isError, JSON.stringify(result)).toBeFalsy();
  return JSON.parse(result.content[0].text) as Json;
};

describe('the queue', () => {
  it('reaches the Android while the PC is off, and the PC later', async () => {
    const { access } = await link();
    const pc = await newPc();
    const android = await newAndroid(pc);
    await pc.leave();

    const sent = send(access, 'hola 👋');
    const got = await android.take();
    expect(got.head).toEqual({ kind: 'text', label: 'Claude', text: 'hola 👋' });
    expect(await sent).toMatchObject({ entregado_a: ['Samsung'], pendiente_en: ['PC de Nico'] });
    expect((await sent).msg_id.replaceAll('-', '')).toBe(got.msg_id);
    expect(got.msg_id[12]).toBe('7');
    expect(await count('bodies')).toBe(1);

    await pc.connect();
    const late = await pc.take();
    // The same for both: that is what lets them recognise it at home.
    for (const same of ['seq', 'msg_id', 'created_at_ms', 'head']) expect(late[same]).toEqual(got[same]);
    await until(async () => (await count('bodies')) === 0);
    expect(await count('pending')).toBe(0);
    expect(await count('items')).toBe(1);
  });

  it('delivers in order, one at a time', async () => {
    const { access } = await link();
    const pc = await newPc();
    await pc.leave();
    for (const text of ['uno', 'dos', 'tres']) await send(access, text);
    await pc.connect();
    expect((await pc.receive()).head.text).toBe('uno');
    await pc.hello();
    for (const text of ['uno', 'dos', 'tres']) expect((await pc.take()).head.text).toBe(text);
  });

  it('numbers without gaps what comes at once', async () => {
    const { access } = await link();
    const pc = await newPc();
    const all = Array.from({ length: 8 }, (_, i) => send(access, `n${i}`));
    for (let i = 0; i < 8; i++) await pc.take();
    await Promise.all(all);
    expect([...pc.history.keys()]).toEqual([1, 2, 3, 4, 5, 6, 7, 8]);
    expect(new Set([...pc.history.values()].map((m) => m!.head.text)).size).toBe(8);
  });

  it('carries whole files, and refuses the ones that are not right', async () => {
    const { access } = await link();
    const pc = await newPc();
    const bytes = new Uint8Array(1536 * 1024).map((_, i) => i * 7);
    const sent = use(access, 'enviar_archivo', {
      modo: 'contenido_nube', nombre: 'a.bin', contenido_base64: toBase64(bytes), comentario: 'mira',
    });
    const got = await pc.take();
    expect(got.head).toEqual({ kind: 'file', label: 'Claude', name: 'a.bin', comment: 'mira' });
    expect(toHex(await crypto.subtle.digest('SHA-256', got.file))).toBe(toHex(await crypto.subtle.digest('SHA-256', bytes)));
    expect((await sent).isError).toBeFalsy();

    for (const wrong of [
      { contenido_base64: 'no es base64' },
      { contenido_base64: 'QQ' },
      { contenido_texto: '' },
      { contenido_texto: 'a', contenido_base64: 'QQ==' },
    ]) {
      const refused = await use(access, 'enviar_archivo', { modo: 'contenido_nube', nombre: 'a', ...wrong });
      expect(refused.isError, JSON.stringify(wrong)).toBe(true);
    }
    expect(await count('items')).toBe(1);
  });

  it('keeps nothing readable', async () => {
    const { access } = await link();
    const pc = await newPc();
    await pc.leave();
    await send(access, 'SECRETO-EN-CLARO');
    const [body] = await rows('SELECT * FROM bodies');
    const text = [body!.data, body!.epk].map((b) => new TextDecoder('latin1').decode(b as ArrayBuffer)).join();
    expect(text).not.toContain('SECRETO');
  });

  it('gives empty marks to one that is linked later', async () => {
    const { access } = await link();
    const pc = await newPc();
    for (const text of ['uno', 'dos']) {
      const sent = send(access, text);
      await pc.take();
      await sent;
    }
    const android = await newAndroid(pc);
    expect(await android.takeMarks()).toEqual([1, 2]);
    const sent = send(access, 'tres');
    expect((await android.take()).seq).toBe(3);
    await pc.take();
    expect(await sent).toMatchObject({ pendiente_en: [] });
  });

  it('forgets after a week, leaving the marks', async () => {
    const { access } = await link();
    const pc = await newPc();
    await pc.leave();
    await send(access, 'viejo');
    expect(await inRelay((s) => s.storage.getAlarm())).toBeGreaterThan(Date.now() + KEEP_FOR - 60_000);
    await rows('UPDATE bodies SET expires_at = ?', Date.now() - 1);
    await send(access, 'nuevo');
    await inRelay((_, relay: Relay) => relay.alarm());
    expect(await count('bodies')).toBe(1);
    await pc.connect();
    expect(await pc.takeMarks()).toEqual([1]);
    expect((await pc.take()).head.text).toBe('nuevo');
  });

  it('does not send again what came through the home network', async () => {
    const { access } = await link();
    const pc = await newPc();
    await pc.leave();
    for (const text of ['uno', 'archivo a medias', 'tres']) await send(access, text);
    pc.have = 2;
    await pc.connect(undefined, [2]);
    // It has the message but not its file.
    expect((await pc.take()).seq).toBe(2);
    expect((await pc.take()).seq).toBe(3);
    await until(async () => (await count('bodies')) === 0);
    expect(pc.history.has(1)).toBe(false);
  });

  it('ignores confirmations of what it did not send', async () => {
    const { access } = await link();
    const pc = await newPc();
    await pc.leave();
    await send(access, 'uno');
    await pc.connect();
    await pc.receive();
    for (const seq of [2, 99, '1', null]) pc.line.say({ type: 'ack', seq });
    await pc.hello();
    expect((await pc.take()).seq).toBe(1);
  });

  it('sends nothing sealed for a key that changed', async () => {
    const { access } = await link();
    const pc = await newPc();
    await pc.leave();
    await send(access, 'para la clave anterior');
    await pc.newKey();
    await pc.connect();
    expect(await pc.takeMarks()).toEqual([1]);
    expect(await count('bodies')).toBe(0);
  });

  it('keeps what is pending when the PC is linked again', async () => {
    const { access } = await link();
    const pc = await newPc();
    await pc.leave();
    await send(access, 'uno');
    await pc.connect(`Owner ${KEY}`);
    expect((await pc.take()).head.text).toBe('uno');
  });
});

describe('devices', () => {
  it('links an Android once with each code', async () => {
    const pc = await newPc();
    const old = await codeFrom(pc);
    const code = await codeFrom(pc);
    expect(code).toMatch(/^[0-9a-f]{64}$/);
    const tryCode = (c: string) => dial(`Code ${c}`, { 'x-relay-protocol': '2' });
    expect((await tryCode(old)).status).toBe(401);
    await new Device('Samsung').connect(`Code ${code}`);
    expect((await tryCode(code)).status).toBe(401);

    const late = await codeFrom(pc);
    await rows('UPDATE codes SET expires_at = ?', Date.now() - 1);
    expect((await tryCode(late)).status).toBe(401);
    expect(await count('devices')).toBe(2);
  });

  it('lets only the PC add or remove others', async () => {
    const pc = await newPc();
    const android = await newAndroid(pc);
    android.line.say({ type: 'new_code' });
    android.line.say({ type: 'remove_device', device_id: 'pc' });
    await android.hello();
    await until(async () => (await count('devices')) === 2);
    expect(await count('codes')).toBe(0);
    pc.line.say({ type: 'remove_device', device_id: android.id });
    expect(await android.line.whenClosed()).toBe(4002);
    expect((await dial(`Bearer ${android.token}`, { 'x-relay-protocol': '2' })).status).toBe(401);
    expect(pc.line.closed).toBeNull();
  });

  it('drops what was waiting for one that is removed', async () => {
    const { access } = await link();
    const pc = await newPc();
    const android = await newAndroid(pc);
    await android.leave();
    const sent = send(access, 'x');
    await pc.take();
    expect(await sent).toMatchObject({ pendiente_en: ['Samsung'] });
    pc.line.say({ type: 'remove_device', device_id: android.id });
    await until(async () => (await count('bodies')) === 0);
  });

  it('does not close one when another connects', async () => {
    const pc = await newPc();
    const android = await newAndroid(pc);
    const before = android.line;
    await android.connect();
    expect(await before.whenClosed()).toBe(4001);
    expect(pc.line.closed).toBeNull();
  });

  it('lists all of them, with what the PC sees at home', async () => {
    const { access } = await link();
    const pc = await newPc();
    const android = await newAndroid(pc);
    await android.leave();
    const asked = use(access, 'listar_equipos');
    await pc.line.answerNext({ ok: true, data: { pc: {}, equipos: [{ nombre: 'Tablet', en_linea: true }] } });
    expect(JSON.parse((await asked).content[0].text)).toEqual({
      vinculados: [
        { nombre: 'PC de Nico', tipo: 'pc', en_linea: true, pendientes: 0 },
        { nombre: 'Samsung', tipo: 'android', en_linea: false, pendientes: 0 },
      ],
      red_del_pc: [{ nombre: 'Tablet', en_linea: true }],
    });
  });

  it('still asks the PC for what only it can do', async () => {
    const { access } = await link();
    const pc = await newPc();
    await newAndroid(pc);
    const asked = use(access, 'enviar_archivo', { modo: 'carpeta_pc', nombre: 'a.pdf' });
    expect((await pc.line.answerNext({ ok: true, data: { nombre: 'a.pdf' } })).tool).toBe('enviar_archivo');
    expect((await asked).isError).toBeFalsy();
    await pc.leave();
    expect((await use(access, 'sacar_pantallazo')).content[0].text).toContain('El PC no está conectado');
    expect(await count('items')).toBe(0);
  });

  it('refuses keys that protect nothing', async () => {
    expect(await isUsableKey(new Uint8Array(32))).toBe(false);
    expect(await isUsableKey(new Uint8Array(31))).toBe(false);
    const response = await dial(`Owner ${KEY}`, { 'x-relay-protocol': '2' });
    const line = track(new Line(response.webSocket!));
    line.say({ type: 'hello', name: 'x', public_key: toBase64(new Uint8Array(32)), have: 0, except: [] });
    expect(await line.whenClosed()).toBe(1008);
  });
});

describe('from v0.7', () => {
  it('keeps the PC linked and works as before until it is updated', async () => {
    const { access } = await link();
    const before = await connectPc();
    const { token } = await before.next('paired');
    // As v0.7.1 left it, with the PC still connected.
    await inRelay((s) => {
      for (const w of s.getWebSockets()) w.serializeAttachment({ since: Date.now() });
      s.storage.sql.exec('CREATE TABLE pc (id INTEGER PRIMARY KEY CHECK (id = 1), token_hash TEXT NOT NULL)');
      s.storage.sql.exec('INSERT INTO pc SELECT 1, token_hash FROM devices');
      s.storage.sql.exec('DELETE FROM devices');
      s.storage.sql.exec('DELETE FROM meta');
    });
    await inRelay((s, relay) => new (relay.constructor as new (s: DurableObjectState, e: unknown) => Relay)(s, {}));
    expect(await before.whenClosed()).toBe(1012);

    const old = await connectPc(`Bearer ${token}`);
    const sent = use(access, 'enviar_mensaje', { texto: 'hola' });
    expect((await old.answerNext({ ok: true, data: { msg_id: 'abc' } })).args).toEqual({ texto: 'hola' });
    expect(JSON.parse((await sent).content[0].text)).toEqual({ msg_id: 'abc' });
    expect(await count('items')).toBe(0);
    expect(old.messages.filter((m) => m.type !== 'assistants')).toEqual([]);

    const updated = new Device('PC de Nico');
    updated.token = token;
    await updated.connect();
    const direct = send(access, 'directo');
    expect((await updated.take()).head.text).toBe('directo');
    expect(await direct).toMatchObject({ entregado_a: ['PC de Nico'] });
    updated.line.say({ type: 'unlink' });
    expect(await updated.line.whenClosed()).toBe(4002);
    expect(await count('pc')).toBe(0);
    await inRelay((s) => s.storage.sql.exec('DROP TABLE pc'));
  });
});

describe('the seal', () => {
  it('is the one that the apps open', async () => {
    const privateKey = await crypto.subtle.importKey('jwk', vector.device.jwk, X25519, false, ['deriveBits']);
    const publicKey = fromBase64(vector.device.public_key)!;
    const opened = await unseal({ ...vector.item, data: fromBase64(vector.item.data)! }, vector.relay_id, { privateKey, publicKey });
    expect(opened.head).toEqual(vector.head);
    expect(toBase64(opened.file)).toBe(vector.file);
  });

  it('does not open if anything about it changes', async () => {
    const pair = (await crypto.subtle.generateKey(X25519, false, ['deriveBits'])) as CryptoKeyPair;
    const publicKey = await raw(pair.publicKey);
    const [relayId, msgId, createdAt] = [new Uint8Array(16).fill(1), new Uint8Array(16).fill(2), 1_800_000_000_000];
    const { epk, data, keys } = await seal(withHead({ a: 1 }), { relayId, msgId, createdAt }, [publicKey]);
    const item = { epk: toBase64(epk), key: toBase64(keys[0]!), data, msg_id: toHex(msgId), created_at_ms: createdAt };
    const mine = { privateKey: pair.privateKey, publicKey };
    expect((await unseal(item, toHex(relayId), mine)).head).toEqual({ a: 1 });
    await expect(unseal({ ...item, created_at_ms: createdAt + 1 }, toHex(relayId), mine)).rejects.toThrow();
    await expect(unseal({ ...item, msg_id: '00'.repeat(16) }, toHex(relayId), mine)).rejects.toThrow();
    await expect(unseal(item, '00'.repeat(16), mine)).rejects.toThrow();
  });
});
