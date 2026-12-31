import { DurableObject } from 'cloudflare:workers';
import { fromBase64, newMessageId, randomHex, toBase64, toHex, toUuid } from './bytes';
import type { Env } from './env';
import { sha256Hex } from './owner';
import { KEEP_FOR, Queue } from './queue';
import { isUsableKey, seal, withHead, type Head } from './seal';

export const TOOLS = ['listar_equipos', 'enviar_mensaje', 'enviar_archivo', 'sacar_pantallazo'] as const;
export type Tool = (typeof TOOLS)[number];

export interface Assistant {
  id: string;
  label: string;
  /** Verified domain of the service, such as claude.ai. */
  client: string;
  linked_at_ms: number;
  last_used_at_ms: number | null;
}

export type CallResult =
  | { status: 'ok'; data: Record<string, unknown> }
  /** The PC answered that it could not do it. */
  | { status: 'failed'; message: string }
  /** The assistant was revoked or its link was replaced. */
  | { status: 'unlinked' }
  | { status: 'offline' }
  | { status: 'limited'; retry_after_s: number }
  /** It was sent to the PC and no answer came: it may have been done. */
  | { status: 'unknown' };

type Kind = 'pc' | 'android';

/** Protocol 1 is the PC up to v0.7, which does everything by itself and knows nothing of the queue. */
type Device = {
  id: string;
  kind: Kind;
  name: string;
  protocol: number;
  public_key: ArrayBuffer | null;
  linked_at: number;
  last_seen: number;
};

/** What is remembered of a connection while the object sleeps. */
type Line = {
  device: string;
  since: number;
  /** Up to where it has the queue. Missing until it says so. */
  cursor?: number;
  /** The number it was sent and has not confirmed: one at a time. */
  sending?: number;
};

const MINUTE = 60_000;
const HOUR = 60 * MINUTE;

/** Calls per minute and per hour of each assistant. */
const LIMITS: Record<Tool, { minute: number; hour: number }> = {
  listar_equipos: { minute: 20, hour: 300 },
  enviar_mensaje: { minute: 15, hour: 100 },
  enviar_archivo: { minute: 5, hour: 30 },
  sacar_pantallazo: { minute: 2, hour: 10 },
};
const GLOBAL_PER_MINUTE = 40;
const KEY_ATTEMPTS = { count: 10, window: 10 * MINUTE };
export const MAX_ASSISTANTS = 20;
/** Of a file written by an assistant, once decoded. */
export const MAX_FILE_BYTES = 1536 * 1024;

/** A file of several gigabytes takes a while to be read. */
const CALL_TIMEOUT = 50_000;
/**
 * The PC says "ping" every 30 s and Android less often, to save battery. Without one for this long,
 * the device is asleep or lost its network.
 */
const SILENCE: Record<Kind, number> = { pc: 75_000, android: 300_000 };
/** Of what a device sends: at most, the small copy of a screenshot. */
const MAX_DEVICE_MESSAGE = 1024 * 1024;
/** How long an assistant waits to know which devices got what it sent. */
const DELIVERY_WAIT = 4_000;
/** There is a single PC: the one that takes screenshots and has the folder. */
const PC = 'pc';
const MAX_DEVICES = 8;
const MAX_NAME = 64;
/** A code links one Android, once. */
export const CODE_LIFE = 5 * MINUTE;

/** Why the PC must not connect again by itself. */
export const CLOSE_REPLACED = 4001;
export const CLOSE_UNLINKED = 4002;

type Pending = { resolve: (result: CallResult) => void; timer: ReturnType<typeof setTimeout> };

type Waiting = { devices: Set<string>; done: () => void };

/**
 * Holds the connections that the devices open. What the assistants send goes to all of them, and
 * waits here sealed for the ones that are away. What only the PC can do is passed to it.
 */
export class Relay extends DurableObject<Env> {
  private readonly sql = this.ctx.storage.sql;
  /** Calls waiting for the PC. While there is one, the object is not put to sleep. */
  private readonly pending = new Map<string, Pending>();
  /** Messages whose arrival an assistant is waiting to know about. */
  private readonly arrivals = new Map<number, Waiting>();
  private readonly queue: Queue;

  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    // Answered without waking the object up, so an idle PC costs nothing.
    ctx.setWebSocketAutoResponse(new WebSocketRequestResponsePair('ping', 'pong'));
    this.sql.exec(`
      CREATE TABLE IF NOT EXISTS devices (
        id TEXT PRIMARY KEY, kind TEXT NOT NULL, name TEXT NOT NULL, protocol INTEGER NOT NULL,
        token_hash TEXT NOT NULL, public_key BLOB, linked_at INTEGER NOT NULL, last_seen INTEGER NOT NULL);
      CREATE TABLE IF NOT EXISTS codes (hash TEXT PRIMARY KEY, expires_at INTEGER NOT NULL);
      CREATE TABLE IF NOT EXISTS meta (name TEXT PRIMARY KEY, value TEXT NOT NULL);
      CREATE TABLE IF NOT EXISTS assistants (
        id TEXT PRIMARY KEY, label TEXT NOT NULL, client TEXT NOT NULL,
        linked_at INTEGER NOT NULL, last_used_at INTEGER);
      CREATE TABLE IF NOT EXISTS events (at INTEGER NOT NULL, who TEXT NOT NULL, what TEXT NOT NULL);
      CREATE INDEX IF NOT EXISTS events_at ON events (at);
    `);
    this.queue = new Queue(this.sql);
    ctx.storage.transactionSync(() => this.bringFromV07());
    // A connection can outlive an update of the relay. One made with v0.7 does not say whose it is,
    // so it could not be found: the PC connects again by itself.
    for (const socket of ctx.getWebSockets()) {
      if (!lineOf(socket).device) socket.close(1012, 'updated');
    }
  }

  /**
   * The PC linked to v0.7 stays linked. Its table is left as it was, in case that version has to be
   * put back; `forgetOldPc` empties it when what it says stops being true.
   */
  private bringFromV07(): void {
    if (this.meta('relay_id')) return;
    this.sql.exec('INSERT INTO meta (name, value) VALUES (?, ?)', 'relay_id', randomHex(16));
    const had = this.sql.exec(`SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'pc'`).toArray().length > 0;
    if (!had) return;
    this.sql.exec(
      `INSERT INTO devices (id, kind, name, protocol, token_hash, linked_at, last_seen)
       SELECT ?, 'pc', 'PC', 1, token_hash, ?, 0 FROM pc`,
      PC, Date.now(),
    );
  }

  private forgetOldPc(): void {
    const had = this.sql.exec(`SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'pc'`).toArray().length > 0;
    if (had) this.sql.exec('DELETE FROM pc');
  }

  private meta(name: string): string | undefined {
    return this.sql.exec<{ value: string }>('SELECT value FROM meta WHERE name = ?', name).toArray()[0]?.value;
  }

  // -------------------------------------------------------------------------------------------
  // Owner

  /** Note an attempt to use the key. `false` if there were too many from that network. */
  startKeyAttempt(source: string): boolean {
    if (this.countEvents(KEY_ATTEMPTS.window, 'key', source) >= KEY_ATTEMPTS.count) return false;
    this.addEvent(source, 'key');
    return true;
  }

  clearKeyAttempts(source: string): void {
    this.sql.exec(`DELETE FROM events WHERE what = 'key' AND who = ?`, source);
  }

  /**
   * Link an assistant and return its id. One with the same name and service is replaced: it is the
   * same one linked again.
   */
  linkAssistant(label: string, client: string): string | null {
    this.sql.exec('DELETE FROM assistants WHERE label = ? AND client = ?', label, client);
    if (this.assistants().length >= MAX_ASSISTANTS) return null;
    const id = crypto.randomUUID();
    this.sql.exec(
      'INSERT INTO assistants (id, label, client, linked_at) VALUES (?, ?, ?, ?)',
      id, label, client, Date.now(),
    );
    this.sendAssistants();
    return id;
  }

  unlinkAssistant(id: string): void {
    this.sql.exec('DELETE FROM assistants WHERE id = ?', id);
    this.sendAssistants();
  }

  isLinked(id: string): boolean {
    return this.sql.exec('SELECT 1 FROM assistants WHERE id = ?', id).toArray().length > 0;
  }

  private assistants(): Assistant[] {
    return this.sql
      .exec<{ id: string; label: string; client: string; linked_at: number; last_used_at: number | null }>(
        'SELECT * FROM assistants ORDER BY linked_at',
      )
      .toArray()
      .map((a) => ({
        id: a.id,
        label: a.label,
        client: a.client,
        linked_at_ms: a.linked_at,
        last_used_at_ms: a.last_used_at,
      }));
  }

  // -------------------------------------------------------------------------------------------
  // Calls

  async call(assistantId: string, tool: Tool, args: Record<string, unknown>): Promise<CallResult> {
    const [assistant] = this.sql
      .exec<{ label: string }>('SELECT label FROM assistants WHERE id = ?', assistantId)
      .toArray();
    if (!assistant) return { status: 'unlinked' };
    const limits = LIMITS[tool];
    if (
      this.countEvents(MINUTE, tool, assistantId) >= limits.minute ||
      this.countEvents(MINUTE, null, null) >= GLOBAL_PER_MINUTE
    ) {
      return { status: 'limited', retry_after_s: 60 };
    }
    if (this.countEvents(HOUR, tool, assistantId) >= limits.hour) {
      return { status: 'limited', retry_after_s: 3600 };
    }
    this.addEvent(assistantId, tool);
    this.sql.exec('UPDATE assistants SET last_used_at = ? WHERE id = ?', Date.now(), assistantId);

    const head = this.isDirect() ? toQueue(assistant.label, tool, args) : null;
    if (typeof head === 'string') return { status: 'failed', message: head };
    if (head) return this.send(head.head, head.content);
    if (tool === 'listar_equipos' && this.isDirect()) return this.listDevices(assistantId, assistant.label);
    return this.askPc(assistantId, assistant.label, tool, args);
  }

  /** Something only the PC can do. */
  private async askPc(assistantId: string, label: string, tool: Tool, args: Record<string, unknown>): Promise<CallResult> {
    const pc = this.connected(PC);
    if (!pc) return { status: 'offline' };
    const id = crypto.randomUUID();
    const answer = new Promise<CallResult>((resolve) => {
      const timer = setTimeout(() => this.settle(id, { status: 'unknown' }), CALL_TIMEOUT);
      this.pending.set(id, { resolve, timer });
    });
    try {
      pc.send(JSON.stringify({ type: 'call', id, assistant: { id: assistantId, label }, tool, args }));
    } catch {
      this.settle(id, { status: 'offline' });
    }
    return answer;
  }

  private settle(id: string, result: CallResult): void {
    const waiting = this.pending.get(id);
    if (!waiting) return;
    this.pending.delete(id);
    clearTimeout(waiting.timer);
    waiting.resolve(result);
  }

  private settleAll(): void {
    for (const id of [...this.pending.keys()]) this.settle(id, { status: 'unknown' });
  }

  private async listDevices(assistantId: string, label: string): Promise<CallResult> {
    const devices = this.devices().map((d) => ({
      nombre: d.name,
      tipo: d.kind,
      en_linea: this.connected(d.id) !== null,
      pendientes: this.queue.countOf(d.id),
    }));
    // The PC also sees the ones that are only in its network.
    const seen = await this.askPc(assistantId, label, 'listar_equipos', {});
    return {
      status: 'ok',
      data: { vinculados: devices, ...(seen.status === 'ok' ? { red_del_pc: seen.data.equipos ?? [] } : {}) },
    };
  }

  // -------------------------------------------------------------------------------------------
  // Queue

  /**
   * Whether the assistants reach the devices without the PC. Not while it has v0.7: it writes what
   * it is asked for as its own, and the rest would have it twice.
   */
  private isDirect(): boolean {
    const devices = this.devices();
    return devices.every((d) => d.protocol >= 2) && devices.some((d) => d.public_key);
  }

  private async send(head: Head, content: Uint8Array | undefined): Promise<CallResult> {
    const whole = withHead(head, content);
    if (!this.queue.hasRoomFor(whole.length)) {
      return { status: 'failed', message: 'Hay demasiado esperando a equipos que no se conectan. No se envió.' };
    }
    const createdAt = Date.now();
    const msgId = newMessageId(createdAt);
    const relayId = this.relayId();
    const targets = this.devices().filter((d) => d.public_key);
    const keys = targets.map((d) => new Uint8Array(d.public_key!));
    const sealed = await seal(whole, { relayId, msgId, createdAt }, keys);

    // Meanwhile one may have been removed, or have changed its key.
    const now = new Map(this.devices().map((d) => [d.id, d.public_key && toBase64(d.public_key)]));
    const still = targets.map((_, i) => i).filter((i) => now.get(targets[i]!.id) === toBase64(keys[i]!));
    if (still.length === 0) return { status: 'offline' };
    const names = new Map(still.map((i) => [targets[i]!.id, targets[i]!.name]));
    const seq = this.ctx.storage.transactionSync(() =>
      this.queue.add(msgId, createdAt, { ...sealed, keys: still.map((i) => sealed.keys[i]!) }, [...names.keys()]),
    );
    if ((await this.ctx.storage.getAlarm()) === null) await this.ctx.storage.setAlarm(createdAt + KEEP_FOR);

    const online = [...names.keys()].filter((id) => this.connected(id));
    for (const id of online) this.push(this.connected(id)!);
    await this.arrival(seq, online);
    const waiting = new Set(this.queue.waitingFor(seq));
    return {
      status: 'ok',
      data: {
        msg_id: toUuid(msgId),
        entregado_a: [...names].filter(([id]) => !waiting.has(id)).map(([, name]) => name),
        pendiente_en: [...names].filter(([id]) => waiting.has(id)).map(([, name]) => name),
        nota: waiting.size === 0 ? 'Entregado.' : 'Enviado. Los pendientes lo reciben al conectarse; espera hasta 7 días.',
      },
    };
  }

  /** Until those devices have it, or a few seconds. */
  private arrival(seq: number, online: string[]): Promise<void> {
    const devices = new Set(this.queue.waitingFor(seq).filter((id) => online.includes(id)));
    if (devices.size === 0) return Promise.resolve();
    return new Promise((resolve) => {
      const done = () => {
        clearTimeout(timer);
        this.arrivals.delete(seq);
        resolve();
      };
      const timer = setTimeout(done, DELIVERY_WAIT);
      this.arrivals.set(seq, { devices, done });
    });
  }

  private arrived(seq: number, device: string): void {
    const waiting = this.arrivals.get(seq);
    if (waiting?.devices.delete(device) && waiting.devices.size === 0) waiting.done();
  }

  /** Send the next thing to a device, if it is not busy with the previous one. */
  private push(socket: WebSocket): void {
    const line = lineOf(socket);
    if (line.cursor === undefined || line.sending !== undefined) return;
    const next = this.queue.next(line.device, line.cursor);
    if (!next) return;
    try {
      if (next.kind === 'item') {
        const { seq, msgId, createdAt, epk, key, data } = this.queue.item(line.device, next.seq);
        const head = {
          type: 'item', seq, msg_id: toHex(msgId), created_at_ms: createdAt, epk: toBase64(epk), key: toBase64(key),
        };
        socket.send(withHead(head, new Uint8Array(data)));
        line.sending = seq;
      } else {
        const items = next.items.map((m) => ({ seq: m.seq, msg_id: toHex(m.msgId), created_at_ms: m.createdAt }));
        socket.send(JSON.stringify({ type: 'marks', items }));
        line.sending = items.at(-1)!.seq;
      }
      socket.serializeAttachment(line);
    } catch {
      // It was closing. It says where it is when it connects again.
    }
  }

  private confirmed(socket: WebSocket, seq: unknown): void {
    const line = lineOf(socket);
    if (line.cursor === undefined || line.sending === undefined || line.sending !== seq) return;
    this.queue.done(line.device, line.sending);
    this.arrived(line.sending, line.device);
    line.cursor = Math.max(line.cursor, line.sending);
    delete line.sending;
    socket.serializeAttachment(line);
    this.push(socket);
  }

  override async alarm(): Promise<void> {
    const next = this.queue.expire(Date.now());
    if (next !== null) await this.ctx.storage.setAlarm(next);
  }

  private relayId(): Uint8Array {
    return Uint8Array.from(this.meta('relay_id')!.match(/../g)!, (b) => parseInt(b, 16));
  }

  // -------------------------------------------------------------------------------------------
  // Devices

  private devices(): Device[] {
    return this.sql.exec<Device>('SELECT * FROM devices ORDER BY linked_at, id').toArray();
  }

  private connected(id: string): WebSocket | null {
    const device = this.devices().find((d) => d.id === id);
    if (!device) return null;
    for (const socket of this.ctx.getWebSockets(id)) {
      if (socket.readyState !== WebSocket.OPEN) continue;
      const ping = this.ctx.getWebSocketAutoResponseTimestamp(socket)?.getTime() ?? 0;
      if (Date.now() - Math.max(lineOf(socket).since, ping) < SILENCE[device.kind]) return socket;
    }
    return null;
  }

  /**
   * Only the Worker gets here, and `x-relay-pair` only after checking the owner's key. An Android
   * links with a code that the PC asked for and showed.
   */
  override async fetch(request: Request): Promise<Response> {
    const protocol = Number(request.headers.get('x-relay-protocol'));
    const authorization = request.headers.get('authorization') ?? '';
    const [, way, secret] = /^(Bearer|Code) ([0-9a-f]{64})$/.exec(authorization) ?? [];
    const hash = secret && (await sha256Hex(secret));
    const token = randomHex(32);
    const tokenHash = await sha256Hex(token);
    const now = Date.now();

    let id: string;
    let isNew = true;
    if (request.headers.get('x-relay-pair') === '1') {
      // Linked again, it keeps what it had pending.
      id = PC;
      this.forgetOldPc();
      this.sql.exec(
        `INSERT INTO devices (id, kind, name, protocol, token_hash, linked_at, last_seen) VALUES (?, 'pc', 'PC', ?, ?, ?, ?)
         ON CONFLICT (id) DO UPDATE SET token_hash = excluded.token_hash, linked_at = excluded.linked_at`,
        id, protocol, tokenHash, now, now,
      );
    } else if (way === 'Code' && protocol >= 2) {
      const used = this.sql.exec('DELETE FROM codes WHERE hash = ? AND expires_at > ? RETURNING 1', hash, now).toArray();
      if (used.length === 0) return new Response(null, { status: 401 });
      this.removeUnfinished();
      if (this.devices().length >= MAX_DEVICES) return new Response(null, { status: 409 });
      id = crypto.randomUUID();
      this.sql.exec(
        `INSERT INTO devices (id, kind, name, protocol, token_hash, linked_at, last_seen)
         VALUES (?, 'android', 'Android', ?, ?, ?, ?)`,
        id, protocol, tokenHash, now, now,
      );
    } else {
      const [known] = this.sql.exec<{ id: string }>('SELECT id FROM devices WHERE token_hash = ?', hash ?? '').toArray();
      if (way !== 'Bearer' || !known) return new Response(null, { status: 401 });
      id = known.id;
      isNew = false;
    }
    this.sql.exec('UPDATE devices SET protocol = ?, last_seen = ? WHERE id = ?', protocol, now, id);

    // The new connection of a device takes the place of its previous one.
    this.close(id, CLOSE_REPLACED, 'replaced');
    if (id === PC) this.settleAll();
    const { 0: client, 1: server } = new WebSocketPair();
    server.serializeAttachment({ device: id, since: now } satisfies Line);
    this.ctx.acceptWebSocket(server, [id]);
    if (isNew) server.send(JSON.stringify({ type: 'paired', token }));
    if (protocol >= 2) server.send(JSON.stringify({ type: 'welcome', relay_id: this.meta('relay_id'), device_id: id }));
    server.send(this.assistantsMessage());
    this.sendDevices();
    return new Response(null, { status: 101, webSocket: client });
  }

  override async webSocketMessage(socket: WebSocket, message: string | ArrayBuffer): Promise<void> {
    if (typeof message !== 'string' || message.length > MAX_DEVICE_MESSAGE) {
      socket.close(1009, 'too big');
      return;
    }
    let said: Record<string, unknown>;
    try {
      said = JSON.parse(message) as Record<string, unknown>;
    } catch {
      return;
    }
    const { device } = lineOf(socket);
    // One that was replaced or removed may still have something on its way.
    if (socket.readyState !== WebSocket.OPEN) return;
    switch (said?.type) {
      case 'hello':
        await this.greet(socket, said);
        break;
      case 'ack':
        this.confirmed(socket, said.seq);
        break;
      case 'result':
        if (device !== PC) break;
        this.settle(
          String(said.id),
          said.ok === true
            ? { status: 'ok', data: (said.data ?? {}) as Record<string, unknown> }
            : { status: 'failed', message: String(said.error ?? 'El PC no pudo hacerlo.') },
        );
        break;
      case 'revoke':
        this.unlinkAssistant(String(said.assistant_id));
        break;
      case 'new_code':
        if (device === PC) await this.giveCode(socket);
        break;
      case 'remove_device':
        if (device === PC) this.removeDevice(String(said.device_id));
        break;
      case 'unlink':
      case 'unlink_pc':
        this.removeDevice(device);
        break;
    }
  }

  /** A device says who it is and what it has. Until then nothing is sent to it. */
  private async greet(socket: WebSocket, said: Record<string, unknown>): Promise<void> {
    const key = typeof said.public_key === 'string' ? fromBase64(said.public_key) : null;
    const { have, except } = said;
    if (
      !key || !Number.isSafeInteger(have) || (have as number) < 0 || !Array.isArray(except) || !(await isUsableKey(key))
    ) {
      socket.close(1008, 'bad hello');
      return;
    }
    if (socket.readyState !== WebSocket.OPEN) return;
    const line = lineOf(socket);
    const device = this.devices().find((d) => d.id === line.device);
    if (!device) return;
    // What was sealed for another key is of no use to it any more.
    if (device.public_key && toBase64(device.public_key) !== toBase64(key)) this.queue.forget(device.id);
    const name = cleanName(said.name) || device.name;
    this.sql.exec('UPDATE devices SET name = ?, public_key = ? WHERE id = ?', name, key, device.id);
    line.cursor = Math.min(have as number, this.queue.last());
    delete line.sending;
    socket.serializeAttachment(line);
    this.queue.doneUpTo(device.id, line.cursor, new Set(except as number[]));
    this.sendDevices();
    this.push(socket);
  }

  private async giveCode(socket: WebSocket): Promise<void> {
    const code = randomHex(32);
    const hash = await sha256Hex(code);
    const expiresAt = Date.now() + CODE_LIFE;
    // Asking for another one cancels the previous one.
    this.sql.exec('DELETE FROM codes');
    this.sql.exec('INSERT INTO codes (hash, expires_at) VALUES (?, ?)', hash, expiresAt);
    socket.send(JSON.stringify({ type: 'code', code, expires_at_ms: expiresAt }));
  }

  private removeDevice(id: string): void {
    this.sql.exec('DELETE FROM devices WHERE id = ?', id);
    this.queue.forget(id);
    if (id === PC) {
      this.forgetOldPc();
      this.sql.exec('DELETE FROM codes');
    }
    this.close(id, CLOSE_UNLINKED, 'unlinked');
    this.sendDevices();
  }

  /** Linked, but the connection dropped before it got its token. */
  private removeUnfinished(): void {
    for (const d of this.devices()) {
      if (d.kind === 'android' && !d.public_key && !this.connected(d.id)) this.removeDevice(d.id);
    }
  }

  private close(id: string, code: number, reason: string): void {
    for (const socket of this.ctx.getWebSockets(id)) {
      try {
        socket.close(code, reason);
      } catch {
        // Already closed.
      }
    }
  }

  override webSocketClose(socket: WebSocket): void {
    const { device } = lineOf(socket);
    if (!device) return;
    // The one that took its place may already be waiting for answers.
    if (this.ctx.getWebSockets(device).some((s) => s !== socket && s.readyState === WebSocket.OPEN)) return;
    if (device === PC) this.settleAll();
    this.sql.exec('UPDATE devices SET last_seen = ? WHERE id = ?', Date.now(), device);
    this.sendDevices();
  }

  override webSocketError(socket: WebSocket): void {
    this.webSocketClose(socket);
  }

  private assistantsMessage(): string {
    return JSON.stringify({ type: 'assistants', items: this.assistants() });
  }

  private sendAssistants(): void {
    this.tell(this.assistantsMessage(), 1);
  }

  private sendDevices(): void {
    const items = this.devices().map((d) => ({
      id: d.id,
      kind: d.kind,
      name: d.name,
      online: this.connected(d.id) !== null,
      linked_at_ms: d.linked_at,
      last_seen_ms: d.last_seen,
    }));
    this.tell(JSON.stringify({ type: 'devices', items }), 2);
  }

  /** To the devices of that protocol or a later one. The rest get it when they connect again. */
  private tell(message: string, protocol: number): void {
    for (const d of this.devices()) {
      if (d.protocol < protocol) continue;
      try {
        this.connected(d.id)?.send(message);
      } catch {
        // It was closing.
      }
    }
  }

  // -------------------------------------------------------------------------------------------
  // Counting

  private addEvent(who: string, what: string): void {
    const now = Date.now();
    this.sql.exec('DELETE FROM events WHERE at < ?', now - HOUR);
    this.sql.exec('INSERT INTO events (at, who, what) VALUES (?, ?, ?)', now, who, what);
  }

  /** `null` counts the calls of every assistant. */
  private countEvents(window: number, what: string | null, who: string | null): number {
    const since = Date.now() - window;
    const rows =
      what === null
        ? this.sql.exec<{ n: number }>(`SELECT COUNT(*) AS n FROM events WHERE at > ? AND what <> 'key'`, since)
        : this.sql.exec<{ n: number }>(
            'SELECT COUNT(*) AS n FROM events WHERE at > ? AND what = ? AND who = ?', since, what, who,
          );
    return rows.one().n;
  }
}

const lineOf = (socket: WebSocket) => socket.deserializeAttachment() as Line;

/** Without anything that could break a line or change the direction of the text. */
function cleanName(given: unknown): string {
  const name = typeof given === 'string' ? given.replace(/[\p{C}\p{Zl}\p{Zp}]/gu, '').trim() : '';
  return [...name].slice(0, MAX_NAME).join('');
}

/** What the devices get without the PC, `null` if it needs it, or why it cannot be sent. */
function toQueue(
  label: string,
  tool: Tool,
  args: Record<string, unknown>,
): { head: Head; content?: Uint8Array } | string | null {
  if (tool === 'enviar_mensaje') return { head: { kind: 'text', label, text: String(args.texto) } };
  if (tool !== 'enviar_archivo' || args.modo !== 'contenido_nube') return null;
  const { contenido_texto: text, contenido_base64: base64, comentario: comment } = args;
  if ((text === undefined) === (base64 === undefined)) return 'Falta el contenido, o viene de las dos formas a la vez.';
  const content = text === undefined ? fromBase64(String(base64)) : new TextEncoder().encode(String(text));
  if (!content) return 'El contenido en base64 no es válido.';
  const name = String(args.nombre);
  if (content.length === 0 || !name.trim()) return 'Falta el nombre o el contenido del archivo.';
  if (content.length > MAX_FILE_BYTES) return 'El archivo supera 1,5 MB.';
  return { head: { kind: 'file', label, name, ...(comment ? { comment: String(comment) } : {}) }, content };
}
