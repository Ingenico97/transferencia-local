import { DurableObject } from 'cloudflare:workers';
import type { Env } from './env';
import { sha256Hex } from './owner';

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

/** A file of several gigabytes takes a while to be read. */
const CALL_TIMEOUT = 50_000;
/** The PC says "ping" every 30 s. Without one for this long, it is asleep or lost its network. */
const PC_SILENCE = 75_000;
/** Of what the PC sends: at most, the small copy of a screenshot. */
const MAX_PC_MESSAGE = 1024 * 1024;

/** Why the PC must not connect again by itself. */
export const CLOSE_REPLACED = 4001;
export const CLOSE_UNLINKED = 4002;

type Pending = { resolve: (result: CallResult) => void; timer: ReturnType<typeof setTimeout> };

/**
 * Holds the connection that the PC opens, and passes to it what the assistants ask for. It never
 * stores messages: only who is linked and when calls were made.
 */
export class Relay extends DurableObject<Env> {
  private readonly sql = this.ctx.storage.sql;
  /** Calls waiting for the PC. While there is one, the object is not put to sleep. */
  private readonly pending = new Map<string, Pending>();

  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    // Answered without waking the object up, so an idle PC costs nothing.
    ctx.setWebSocketAutoResponse(new WebSocketRequestResponsePair('ping', 'pong'));
    this.sql.exec(`
      CREATE TABLE IF NOT EXISTS pc (id INTEGER PRIMARY KEY CHECK (id = 1), token_hash TEXT NOT NULL);
      CREATE TABLE IF NOT EXISTS assistants (
        id TEXT PRIMARY KEY, label TEXT NOT NULL, client TEXT NOT NULL,
        linked_at INTEGER NOT NULL, last_used_at INTEGER);
      CREATE TABLE IF NOT EXISTS events (at INTEGER NOT NULL, who TEXT NOT NULL, what TEXT NOT NULL);
      CREATE INDEX IF NOT EXISTS events_at ON events (at);
    `);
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

    const pc = this.connectedPc();
    if (!pc) return { status: 'offline' };
    const id = crypto.randomUUID();
    const answer = new Promise<CallResult>((resolve) => {
      const timer = setTimeout(() => this.settle(id, { status: 'unknown' }), CALL_TIMEOUT);
      this.pending.set(id, { resolve, timer });
    });
    try {
      pc.send(JSON.stringify({ type: 'call', id, assistant: { id: assistantId, label: assistant.label }, tool, args }));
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

  private connectedPc(): WebSocket | null {
    for (const socket of this.ctx.getWebSockets()) {
      if (socket.readyState !== WebSocket.OPEN) continue;
      const { since } = socket.deserializeAttachment() as { since: number };
      const ping = this.ctx.getWebSocketAutoResponseTimestamp(socket)?.getTime() ?? 0;
      if (Date.now() - Math.max(since, ping) < PC_SILENCE) return socket;
    }
    return null;
  }

  // -------------------------------------------------------------------------------------------
  // PC

  /** Only the Worker gets here, and `x-relay-pair` only after checking the owner's key. */
  override async fetch(request: Request): Promise<Response> {
    let token: string | null = null;
    if (request.headers.get('x-relay-pair') === '1') {
      token = [...crypto.getRandomValues(new Uint8Array(32))].map((b) => b.toString(16).padStart(2, '0')).join('');
      this.sql.exec('INSERT OR REPLACE INTO pc (id, token_hash) VALUES (1, ?)', await sha256Hex(token));
    } else {
      const given = /^Bearer ([0-9a-f]{64})$/.exec(request.headers.get('authorization') ?? '')?.[1];
      const [pc] = this.sql.exec<{ token_hash: string }>('SELECT token_hash FROM pc').toArray();
      if (!given || !pc || (await sha256Hex(given)) !== pc.token_hash) {
        return new Response(null, { status: 401 });
      }
    }

    // A single PC: the new connection takes the place of the previous one.
    for (const old of this.ctx.getWebSockets()) {
      try {
        old.close(CLOSE_REPLACED, 'replaced');
      } catch {
        // Already closed.
      }
    }
    this.settleAll();
    const { 0: client, 1: server } = new WebSocketPair();
    server.serializeAttachment({ since: Date.now() });
    this.ctx.acceptWebSocket(server);
    if (token) server.send(JSON.stringify({ type: 'paired', token }));
    server.send(this.assistantsMessage());
    return new Response(null, { status: 101, webSocket: client });
  }

  override webSocketMessage(socket: WebSocket, message: string | ArrayBuffer): void {
    if (typeof message !== 'string' || message.length > MAX_PC_MESSAGE) {
      socket.close(1009, 'too big');
      return;
    }
    let said: Record<string, unknown>;
    try {
      said = JSON.parse(message) as Record<string, unknown>;
    } catch {
      return;
    }
    switch (said?.type) {
      case 'result':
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
      case 'unlink_pc':
        this.sql.exec('DELETE FROM pc');
        socket.close(CLOSE_UNLINKED, 'unlinked');
        break;
    }
  }

  override webSocketClose(socket: WebSocket): void {
    // The one that took its place may already be waiting for answers.
    if (!this.ctx.getWebSockets().some((s) => s !== socket && s.readyState === WebSocket.OPEN)) {
      this.settleAll();
    }
  }

  override webSocketError(socket: WebSocket): void {
    this.webSocketClose(socket);
  }

  private assistantsMessage(): string {
    return JSON.stringify({ type: 'assistants', items: this.assistants() });
  }

  private sendAssistants(): void {
    try {
      this.connectedPc()?.send(this.assistantsMessage());
    } catch {
      // It gets the list when it connects again.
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
