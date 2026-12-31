import type { Sealed } from './seal';

const DAY = 24 * 60 * 60_000;
export const KEEP_FOR = 7 * DAY;
/** Of everything waiting. The free plan gives 1 GB to each object. */
export const MAX_QUEUE_BYTES = 500 * 1024 * 1024;
/** How many empty numbers are told at once. */
const MAX_MARKS = 500;

/** What is needed to place a message in the history, without its content. */
export type Mark = { seq: number; msgId: ArrayBuffer; createdAt: number };
export type Item = Mark & { epk: ArrayBuffer; key: ArrayBuffer; data: ArrayBuffer };
export type Next = { kind: 'item'; seq: number } | { kind: 'marks'; items: Mark[] } | null;

/**
 * What the assistants sent and some device does not have yet, sealed.
 *
 * The history of the apps only grows without gaps in each origin, and this queue is one more
 * origin. That is why `items` keeps for ever a line for each number, without content: a device
 * that comes late, or that is linked later, gets the empty ones as already deleted.
 */
export class Queue {
  constructor(private readonly sql: SqlStorage) {
    sql.exec(`
      CREATE TABLE IF NOT EXISTS items (seq INTEGER PRIMARY KEY, msg_id BLOB NOT NULL, created_at INTEGER NOT NULL);
      CREATE TABLE IF NOT EXISTS bodies (
        seq INTEGER PRIMARY KEY, size INTEGER NOT NULL, expires_at INTEGER NOT NULL,
        epk BLOB NOT NULL, data BLOB NOT NULL);
      CREATE TABLE IF NOT EXISTS pending (
        device_id TEXT NOT NULL, seq INTEGER NOT NULL, key BLOB NOT NULL, PRIMARY KEY (device_id, seq)) WITHOUT ROWID;
      CREATE INDEX IF NOT EXISTS pending_seq ON pending (seq);
    `);
  }

  last(): number {
    return this.sql.exec<{ n: number }>('SELECT COALESCE(MAX(seq), 0) AS n FROM items').one().n;
  }

  hasRoomFor(bytes: number): boolean {
    const { n } = this.sql.exec<{ n: number }>('SELECT COALESCE(SUM(size), 0) AS n FROM bodies').one();
    return n + bytes <= MAX_QUEUE_BYTES;
  }

  /** The number is given here, once sealed, so that none is ever seen without its content. */
  add(msgId: Uint8Array, createdAt: number, sealed: Sealed, devices: string[]): number {
    const seq = this.last() + 1;
    this.sql.exec('INSERT INTO items (seq, msg_id, created_at) VALUES (?, ?, ?)', seq, msgId, createdAt);
    this.sql.exec(
      'INSERT INTO bodies (seq, size, expires_at, epk, data) VALUES (?, ?, ?, ?, ?)',
      seq, sealed.data.byteLength, createdAt + KEEP_FOR, sealed.epk, sealed.data,
    );
    devices.forEach((id, i) => {
      this.sql.exec('INSERT INTO pending (device_id, seq, key) VALUES (?, ?, ?)', id, seq, sealed.keys[i]!);
    });
    return seq;
  }

  /** What follows for a device that has everything up to `cursor`, except what is still pending. */
  next(device: string, cursor: number): Next {
    const { n } = this.sql
      .exec<{ n: number | null }>('SELECT MIN(seq) AS n FROM pending WHERE device_id = ?', device)
      .one();
    if (n !== null && n <= cursor + 1) return { kind: 'item', seq: n };
    const items = this.sql
      .exec<{ seq: number; msg_id: ArrayBuffer; created_at: number }>(
        'SELECT seq, msg_id, created_at FROM items WHERE seq > ? AND seq < ? ORDER BY seq LIMIT ?',
        cursor, n ?? Number.MAX_SAFE_INTEGER, MAX_MARKS,
      )
      .toArray()
      .map((i) => ({ seq: i.seq, msgId: i.msg_id, createdAt: i.created_at }));
    return items.length > 0 ? { kind: 'marks', items } : null;
  }

  item(device: string, seq: number): Item {
    const row = this.sql
      .exec<{ msg_id: ArrayBuffer; created_at: number; epk: ArrayBuffer; key: ArrayBuffer; data: ArrayBuffer }>(
        `SELECT items.msg_id, items.created_at, bodies.epk, pending.key, bodies.data
         FROM pending JOIN items USING (seq) JOIN bodies USING (seq)
         WHERE pending.device_id = ? AND pending.seq = ?`,
        device, seq,
      )
      .one();
    return { seq, msgId: row.msg_id, createdAt: row.created_at, epk: row.epk, key: row.key, data: row.data };
  }

  /** The device has it whole. Once all of them do, nothing of it stays here. */
  done(device: string, seq: number): void {
    this.sql.exec('DELETE FROM pending WHERE device_id = ? AND seq = ?', device, seq);
    this.dropFinished(seq);
  }

  /** It got the rest from another device, in the home network. */
  doneUpTo(device: string, seq: number, except: ReadonlySet<number>): void {
    for (const pending of this.pendingOf(device)) {
      if (pending <= seq && !except.has(pending)) this.done(device, pending);
    }
  }

  /** It will not come for what it had pending. */
  forget(device: string): void {
    const seqs = this.pendingOf(device);
    this.sql.exec('DELETE FROM pending WHERE device_id = ?', device);
    for (const seq of seqs) this.dropFinished(seq);
  }

  countOf(device: string): number {
    return this.sql.exec<{ n: number }>('SELECT COUNT(*) AS n FROM pending WHERE device_id = ?', device).one().n;
  }

  waitingFor(seq: number): string[] {
    return this.sql
      .exec<{ device_id: string }>('SELECT device_id FROM pending WHERE seq = ?', seq)
      .toArray()
      .map((p) => p.device_id);
  }

  /** Delete what nobody came for in time, and say when to look again. */
  expire(now: number): number | null {
    this.sql.exec('DELETE FROM pending WHERE seq IN (SELECT seq FROM bodies WHERE expires_at <= ?)', now);
    this.sql.exec('DELETE FROM bodies WHERE expires_at <= ?', now);
    return this.sql.exec<{ n: number | null }>('SELECT MIN(expires_at) AS n FROM bodies').one().n;
  }

  private pendingOf(device: string): number[] {
    return this.sql
      .exec<{ seq: number }>('SELECT seq FROM pending WHERE device_id = ? ORDER BY seq', device)
      .toArray()
      .map((p) => p.seq);
  }

  private dropFinished(seq: number): void {
    this.sql.exec('DELETE FROM bodies WHERE seq = ? AND NOT EXISTS (SELECT 1 FROM pending WHERE seq = ?)', seq, seq);
  }
}
