import { env as testEnv, runInDurableObject } from 'cloudflare:test';
import { exports } from 'cloudflare:workers';
import { afterEach, beforeEach, expect } from 'vitest';
import type { Env } from '../src/env';
import type { Relay } from '../src/relay';

export const env = testEnv as unknown as Env;
export const SELF = (exports as unknown as { default: Fetcher }).default;
export const ORIGIN = 'https://relevo.example';
export const KEY = 'clave-de-prueba-0123456789abcdef';
export const CLAUDE = 'https://claude.ai/oauth/client.json';
export const CHATGPT = 'https://chatgpt.com/oauth/client.json';
export const CALLBACKS: Record<string, string> = {
  [CLAUDE]: 'https://claude.ai/api/mcp/auth_callback',
  [CHATGPT]: 'https://chatgpt.com/connector_platform_oauth_redirect',
  'https://raro.example/client.json': 'https://raro.example/cb',
};
export const VERIFIER = 'v'.repeat(64);

export type Json = Record<string, any>;
let ip = 0;
export const newIp = () => `203.0.113.${++ip}`;
export const TABLES = ['devices', 'codes', 'items', 'bodies', 'pending', 'assistants', 'events'];
export const relay = () => env.RELAY.get(env.RELAY.idFromName('owner'));

/** With what the object stores. */
export function inRelay<T>(work: (state: DurableObjectState, relay: Relay) => T | Promise<T>): Promise<T> {
  return runInDurableObject(relay(), (object: Relay, state) => work(state, object));
}

export function fetchRelay(path: string, init: RequestInit = {}): Promise<Response> {
  return SELF.fetch(`${ORIGIN}${path}`, { redirect: 'manual', ...init });
}

export async function authorizePath(client: string, extra: Record<string, string> = {}): Promise<string> {
  const digest = new Uint8Array(await crypto.subtle.digest('SHA-256', new TextEncoder().encode(VERIFIER)));
  const challenge = btoa(String.fromCharCode(...digest)).replace(/\+/g, '-').replace(/\//g, '_').replace(/=/g, '');
  return `/authorize?${new URLSearchParams({
    response_type: 'code',
    client_id: client,
    redirect_uri: CALLBACKS[client]!,
    code_challenge: challenge,
    code_challenge_method: 'S256',
    state: 'estado',
    resource: `${ORIGIN}/mcp`,
    ...extra,
  })}`;
}

export async function approve(client: string, label: string, key = KEY, from = newIp()): Promise<Response> {
  const body = new URLSearchParams({ label, key }).toString();
  return fetchRelay(await authorizePath(client), {
    method: 'POST',
    headers: {
      'content-type': 'application/x-www-form-urlencoded',
      'content-length': String(body.length),
      'cf-connecting-ip': from,
    },
    body,
  });
}

export async function tokens(params: Record<string, string>): Promise<Response> {
  return fetchRelay('/oauth/token', {
    method: 'POST',
    headers: { 'content-type': 'application/x-www-form-urlencoded' },
    body: new URLSearchParams(params).toString(),
  });
}

export async function link(client = CLAUDE, label = 'Claude'): Promise<{ access: string; refresh: string }> {
  const response = await approve(client, label);
  expect(response.status).toBe(302);
  const back = new URL(response.headers.get('location')!);
  expect(back.origin + back.pathname).toBe(CALLBACKS[client]);
  expect(back.searchParams.get('state')).toBe('estado');
  const got = (await (
    await tokens({
      grant_type: 'authorization_code',
      code: back.searchParams.get('code')!,
      client_id: client,
      redirect_uri: CALLBACKS[client]!,
      code_verifier: VERIFIER,
    })
  ).json()) as Json;
  return { access: got.access_token, refresh: got.refresh_token };
}

export async function rpc(access: string, method: string, params: Json = {}, headers: Record<string, string> = {}) {
  return fetchRelay('/mcp', {
    method: 'POST',
    headers: {
      authorization: `Bearer ${access}`,
      'content-type': 'application/json',
      accept: 'application/json, text/event-stream',
      'mcp-protocol-version': '2025-11-25',
      ...headers,
    },
    body: JSON.stringify({ jsonrpc: '2.0', id: 1, method, params }),
  });
}

/** The answer, whether it comes as JSON or as a single event. */
export async function answer(response: Response): Promise<Json> {
  const text = await response.text();
  return JSON.parse(text.startsWith('{') ? text : /^data: (\{.*)$/m.exec(text)![1]!);
}

export async function use(access: string, name: string, args: Json = {}): Promise<Json> {
  const response = await rpc(access, 'tools/call', { name, arguments: args });
  expect(response.status).toBe(200);
  return (await answer(response)).result;
}

/** An item is its head, with its length before it, and what is sealed. */
export function readItem(frame: ArrayBuffer): Json {
  const length = new DataView(frame).getUint32(0);
  return { ...JSON.parse(new TextDecoder().decode(new Uint8Array(frame, 4, length))), data: frame.slice(4 + length) };
}

export class Line {
  readonly messages: Json[] = [];
  closed: number | null = null;
  private waiting: (() => void)[] = [];

  constructor(readonly socket: WebSocket) {
    socket.binaryType = 'arraybuffer';
    socket.accept();
    socket.addEventListener('message', (e) => {
      if (e.data === 'pong') return;
      this.messages.push(typeof e.data === 'string' ? JSON.parse(e.data) : readItem(e.data as ArrayBuffer));
      this.waiting.splice(0).forEach((f) => f());
    });
    socket.addEventListener('close', (e) => {
      this.closed = e.code;
      this.waiting.splice(0).forEach((f) => f());
    });
  }

  async next(type: string): Promise<Json> {
    for (;;) {
      const at = this.messages.findIndex((m) => m.type === type);
      if (at >= 0) return this.messages.splice(at, 1)[0]!;
      await new Promise<void>((resolve) => this.waiting.push(resolve));
    }
  }

  async whenClosed(): Promise<number> {
    while (this.closed === null) await new Promise<void>((resolve) => this.waiting.push(resolve));
    return this.closed;
  }

  say(message: Json) {
    this.socket.send(JSON.stringify(message));
  }

  async answerNext(reply: Json): Promise<Json> {
    const call = await this.next('call');
    this.say({ type: 'result', id: call.id, ...reply });
    return call;
  }
}

export const open: Line[] = [];
beforeEach(async () => {
  await inRelay(async (state) => {
    for (const s of state.getWebSockets()) s.close(1000);
    for (const table of TABLES) state.storage.sql.exec(`DELETE FROM ${table}`);
    await state.storage.deleteAlarm();
  });
  for (const { name } of (await env.OAUTH_KV.list()).keys) await env.OAUTH_KV.delete(name);
});
afterEach(() => open.splice(0).forEach((pc) => pc.closed === null && pc.socket.close(1000)));

export function dial(authorization: string, headers: Record<string, string> = {}): Promise<Response> {
  return fetchRelay('/device', {
    headers: { upgrade: 'websocket', 'x-relay-protocol': '1', 'cf-connecting-ip': newIp(), authorization, ...headers },
  });
}

export async function connectPc(authorization = `Owner ${KEY}`): Promise<Line> {
  const response = await dial(authorization);
  expect(response.status).toBe(101);
  return track(new Line(response.webSocket!));
}

export function track<T extends Line>(line: T): T {
  open.push(line);
  return line;
}
