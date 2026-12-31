import { env as testEnv, runInDurableObject } from 'cloudflare:test';
import { exports } from 'cloudflare:workers';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import type { Env } from '../src/env';
import { networkOf } from '../src/owner';
import type { Relay } from '../src/relay';

const env = testEnv as unknown as Env;
const SELF = (exports as unknown as { default: Fetcher }).default;
const ORIGIN = 'https://relevo.example';
const KEY = 'clave-de-prueba-0123456789abcdef';
const CLAUDE = 'https://claude.ai/oauth/client.json';
const CHATGPT = 'https://chatgpt.com/oauth/client.json';
const CALLBACKS: Record<string, string> = {
  [CLAUDE]: 'https://claude.ai/api/mcp/auth_callback',
  [CHATGPT]: 'https://chatgpt.com/connector_platform_oauth_redirect',
  'https://raro.example/client.json': 'https://raro.example/cb',
};
const VERIFIER = 'v'.repeat(64);

type Json = Record<string, any>;
let ip = 0;
const newIp = () => `203.0.113.${++ip}`;
const relay = () => env.RELAY.get(env.RELAY.idFromName('owner'));

function fetchRelay(path: string, init: RequestInit = {}): Promise<Response> {
  return SELF.fetch(`${ORIGIN}${path}`, { redirect: 'manual', ...init });
}

async function authorizePath(client: string, extra: Record<string, string> = {}): Promise<string> {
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

async function approve(client: string, label: string, key = KEY, from = newIp()): Promise<Response> {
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

async function tokens(params: Record<string, string>): Promise<Response> {
  return fetchRelay('/oauth/token', {
    method: 'POST',
    headers: { 'content-type': 'application/x-www-form-urlencoded' },
    body: new URLSearchParams(params).toString(),
  });
}

async function link(client = CLAUDE, label = 'Claude'): Promise<{ access: string; refresh: string }> {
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

async function rpc(access: string, method: string, params: Json = {}, headers: Record<string, string> = {}) {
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
async function answer(response: Response): Promise<Json> {
  const text = await response.text();
  return JSON.parse(text.startsWith('{') ? text : /^data: (\{.*)$/m.exec(text)![1]!);
}

async function use(access: string, name: string, args: Json = {}): Promise<Json> {
  const response = await rpc(access, 'tools/call', { name, arguments: args });
  expect(response.status).toBe(200);
  return (await answer(response)).result;
}

class Pc {
  readonly messages: Json[] = [];
  closed: number | null = null;
  private waiting: (() => void)[] = [];

  constructor(readonly socket: WebSocket) {
    socket.accept();
    socket.addEventListener('message', (e) => {
      if (e.data === 'pong') return;
      this.messages.push(JSON.parse(e.data as string));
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

const open: Pc[] = [];
beforeEach(async () => {
  await runInDurableObject(relay(), (_: Relay, state) => {
    for (const table of ['pc', 'assistants', 'events']) state.storage.sql.exec(`DELETE FROM ${table}`);
  });
  for (const { name } of (await env.OAUTH_KV.list()).keys) await env.OAUTH_KV.delete(name);
});
afterEach(() => open.splice(0).forEach((pc) => pc.closed === null && pc.socket.close(1000)));

function dial(authorization: string, headers: Record<string, string> = {}): Promise<Response> {
  return fetchRelay('/device', {
    headers: { upgrade: 'websocket', 'x-relay-protocol': '1', 'cf-connecting-ip': newIp(), authorization, ...headers },
  });
}

async function connectPc(authorization = `Owner ${KEY}`): Promise<Pc> {
  const response = await dial(authorization);
  expect(response.status).toBe(101);
  const pc = new Pc(response.webSocket!);
  open.push(pc);
  return pc;
}

describe('sign-in', () => {
  it('says where to sign in, and does not let anyone register', async () => {
    const denied = await fetchRelay('/mcp', { method: 'POST', body: '{}' });
    expect(denied.status).toBe(401);
    expect(denied.headers.get('www-authenticate')).toContain('/.well-known/oauth-protected-resource/mcp');
    const resource = (await (await fetchRelay('/.well-known/oauth-protected-resource/mcp')).json()) as Json;
    expect(resource.resource).toBe(`${ORIGIN}/mcp`);
    const server = (await (await fetchRelay('/.well-known/oauth-authorization-server')).json()) as Json;
    expect(server.client_id_metadata_document_supported).toBe(true);
    expect(server.code_challenge_methods_supported).toEqual(['S256']);
    expect(server.registration_endpoint).toBeUndefined();
  });

  it('shows who is asking, without scripts or frames', async () => {
    const page = await fetchRelay(await authorizePath(CLAUDE));
    expect(page.status).toBe(200);
    expect(page.headers.get('content-security-policy')).toContain("frame-ancestors 'none'");
    const text = await page.text();
    expect(text).toContain('¿Vincular Claude con tu PC?');
    expect(text).not.toContain('No es un asistente conocido');

    const odd = await (await fetchRelay(await authorizePath('https://raro.example/client.json'))).text();
    expect(odd).toContain('No es un asistente conocido');
    expect(odd).toContain('raro.example');
    expect(odd).not.toContain('<script>');
  });

  it('writes nothing until the key is right', async () => {
    await fetchRelay(await authorizePath(CLAUDE));
    await fetchRelay(await authorizePath('https://raro.example/client.json'));
    expect((await approve(CLAUDE, 'Claude', 'x'.repeat(32))).status).toBe(403);
    const keys = (await env.OAUTH_KV.list()).keys.map((k) => k.name);
    expect(keys.filter((k) => k.startsWith('grant:') || k.startsWith('token:'))).toEqual([]);
    expect(keys.filter((k) => k.includes('raro.example'))).toEqual([]);
  });

  it('never sends a code to another address', async () => {
    const page = await fetchRelay(await authorizePath(CLAUDE, { redirect_uri: 'https://raro.example/cb' }));
    expect(page.status).toBe(400);
    expect(page.headers.get('location')).toBeNull();
  });

  it('stops whoever guesses the key, but only them', async () => {
    const thief = newIp();
    for (let i = 0; i < 10; i++) expect((await approve(CLAUDE, 'Claude', `mala-${i}`, thief)).status).toBe(403);
    expect((await approve(CLAUDE, 'Claude', KEY, thief)).status).toBe(429);
    expect((await approve(CLAUDE, 'Claude', KEY)).status).toBe(302);
  });

  it('refuses names that could pass for another', async () => {
    for (const label of ['', ' ', 'a]b', '[Claude]', 'x\ny]']) {
      expect((await approve(CLAUDE, label)).status, label).toBe(400);
    }
  });

  it('keeps the session when it is renewed', async () => {
    const { refresh } = await link();
    const again = await tokens({ grant_type: 'refresh_token', refresh_token: refresh, client_id: CLAUDE });
    expect(again.status).toBe(200);
    const { access_token } = (await again.json()) as Json;
    expect((await rpc(access_token, 'tools/list')).status).toBe(200);
  });

  it('groups the addresses of one home', () => {
    expect(networkOf('203.0.113.9')).toBe('203.0.113.9');
    expect(networkOf('2001:db8:1:2:3:4:5:6')).toBe('2001:db8:1:2');
    expect(networkOf('2001:db8::1')).toBe('2001:db8:0:0');
  });
});

describe('assistants', () => {
  it('offers only the fixed tools and keeps nothing open', async () => {
    const { access } = await link();
    const started = await answer(
      await rpc(access, 'initialize', {
        protocolVersion: '2025-11-25',
        capabilities: {},
        clientInfo: { name: 'prueba', version: '1' },
      }),
    );
    expect(started.result.serverInfo.name).toBe('transferencia-local');
    const { tools } = (await answer(await rpc(access, 'tools/list'))).result;
    expect(tools.map((t: Json) => t.name)).toEqual([
      'listar_equipos',
      'enviar_mensaje',
      'enviar_archivo',
      'sacar_pantallazo',
    ]);
    expect(tools.map((t: Json) => t.annotations.readOnlyHint)).toEqual([true, false, false, false]);
    const get = await fetchRelay('/mcp', { headers: { authorization: `Bearer ${access}`, accept: 'text/event-stream' } });
    expect(get.status).toBe(405);
  });

  it('refuses web pages and oversized requests', async () => {
    const { access } = await link();
    expect((await rpc(access, 'tools/list', {}, { origin: 'https://otra.example' })).status).toBe(403);
    expect((await rpc(access, 'tools/call', { name: 'enviar_mensaje', arguments: { texto: 'a'.repeat(2_700_000) } })).status).toBe(413);
    for (const texto of ['   ', 'ñ'.repeat(32_501)]) {
      expect(JSON.stringify(await answer(await rpc(access, 'tools/call', { name: 'enviar_mensaje', arguments: { texto } })))).toMatch(/isError":true|"error"/);
    }
  });

  it('carries a message to the PC and brings its answer', async () => {
    const { access } = await link();
    const pc = await connectPc();
    const sent = use(access, 'enviar_mensaje', { texto: 'hola 👋' });
    const call = await pc.answerNext({ ok: true, data: { msg_id: 'abc' } });
    expect(call).toMatchObject({ tool: 'enviar_mensaje', args: { texto: 'hola 👋' }, assistant: { label: 'Claude' } });
    const result = await sent;
    expect(result.isError).toBeFalsy();
    expect(JSON.parse(result.content[0].text)).toEqual({ msg_id: 'abc' });

    const failed = use(access, 'enviar_mensaje', { texto: 'x' });
    await pc.answerNext({ ok: false, error: 'No hay espacio' });
    expect(await failed).toMatchObject({ isError: true, content: [{ text: 'No hay espacio' }] });
  });

  it('carries files and brings the screenshot as an image', async () => {
    const { access } = await link();
    const pc = await connectPc();
    const big = 'A'.repeat(2 * 1024 * 1024);
    const file = { modo: 'contenido_nube', nombre: 'a.bin', contenido_base64: big };
    const sent = use(access, 'enviar_archivo', file);
    expect((await pc.answerNext({ ok: true, data: { nombre: 'a.bin' } })).args).toEqual(file);
    expect((await sent).content).toHaveLength(1);

    const seen = use(access, 'sacar_pantallazo', { incluir_vista_previa: true });
    const image = 'B'.repeat(480_000);
    await pc.answerNext({ ok: true, data: { ancho: 10, vista_previa: { mime_type: 'image/jpeg', base64: image } } });
    const { content } = await seen;
    expect(JSON.parse(content[0].text)).toEqual({ ancho: 10 });
    expect(content[1]).toEqual({ type: 'image', data: image, mimeType: 'image/jpeg' });

    const plain = use(access, 'sacar_pantallazo');
    await pc.answerNext({ ok: true, data: { ancho: 10 } });
    expect((await plain).content).toHaveLength(1);
    expect((await use(access, 'sacar_pantallazo')).content[0].text).toContain('Demasiadas');
  });

  it('refuses files that do not fit or make no sense', async () => {
    const { access } = await link();
    for (const args of [
      {},
      { modo: 'url', nombre: 'a' },
      { modo: 'carpeta_pc', nombre: '' },
      { modo: 'carpeta_pc', nombre: 'a', comentario: 'ñ'.repeat(2001) },
      { modo: 'contenido_nube', nombre: 'a', contenido_base64: 'A'.repeat(2 * 1024 * 1024 + 4) },
    ]) {
      const got = await answer(await rpc(access, 'tools/call', { name: 'enviar_archivo', arguments: args }));
      expect(JSON.stringify(got)).toMatch(/isError":true|"error"/);
    }
  });

  it('says so when the PC is not there', async () => {
    const { access } = await link();
    expect(await use(access, 'enviar_mensaje', { texto: 'x' })).toMatchObject({ isError: true });
    const list = await use(access, 'listar_equipos');
    expect(JSON.parse(list.content[0].text).pc.en_linea).toBe(false);
  });

  it('does not trust a PC that went silent', async () => {
    const { access } = await link();
    await connectPc();
    await runInDurableObject(relay(), (_: Relay, state) => {
      for (const s of state.getWebSockets()) s.serializeAttachment({ since: Date.now() - 80_000 });
    });
    expect((await use(access, 'enviar_mensaje', { texto: 'x' })).content[0].text).toContain('No se hizo nada');
  });

  it('warns that it may have been sent if the PC leaves halfway', async () => {
    const { access } = await link();
    const pc = await connectPc();
    const sent = use(access, 'enviar_mensaje', { texto: 'x' });
    await pc.next('call');
    pc.socket.close(1000);
    const result = await sent;
    expect(result.isError).toBe(true);
    expect(result.content[0].text).toContain('Puede que sí');
  });

  it('limits each assistant by itself', async () => {
    const claude = await link();
    const chatgpt = await link(CHATGPT, 'ChatGPT');
    for (let i = 0; i < 15; i++) await use(claude.access, 'enviar_mensaje', { texto: 'x' });
    expect((await use(claude.access, 'enviar_mensaje', { texto: 'x' })).content[0].text).toContain('Demasiadas');
    expect((await use(chatgpt.access, 'enviar_mensaje', { texto: 'x' })).content[0].text).not.toContain('Demasiadas');
  });

  it('revokes one at once and leaves the other', async () => {
    const claude = await link();
    const chatgpt = await link(CHATGPT, 'ChatGPT');
    const pc = await connectPc();
    const { items } = await pc.next('assistants');
    expect(items.map((a: Json) => [a.label, a.client])).toEqual([
      ['Claude', 'claude.ai'],
      ['ChatGPT', 'chatgpt.com'],
    ]);
    pc.say({ type: 'revoke', assistant_id: items[0].id });
    expect((await pc.next('assistants')).items).toHaveLength(1);

    const renewed = await tokens({ grant_type: 'refresh_token', refresh_token: claude.refresh, client_id: CLAUDE });
    expect(renewed.status).toBe(400);
    expect((await rpc(claude.access, 'tools/list')).status).toBe(401);
    expect((await env.OAUTH_KV.list({ prefix: 'grant:' })).keys).toHaveLength(1);
    expect((await rpc(chatgpt.access, 'tools/list')).status).toBe(200);
  });

  it('replaces the one that is linked again', async () => {
    const before = await link();
    const after = await link();
    expect((await rpc(before.access, 'tools/list')).status).toBe(401);
    expect((await rpc(after.access, 'tools/list')).status).toBe(200);
  });
});

describe('the PC', () => {
  it('links with the key once and then uses its own token', async () => {
    const first = await connectPc();
    const { token } = await first.next('paired');
    expect(token).toMatch(/^[0-9a-f]{64}$/);
    const second = await connectPc(`Bearer ${token}`);
    expect(await first.whenClosed()).toBe(4001);
    second.socket.send('ping');
    second.say({ type: 'unlink_pc' });
    expect(await second.whenClosed()).toBe(4002);
    expect((await dial(`Bearer ${token}`)).status).toBe(401);
  });

  it('is replaced by another one that links', async () => {
    const { token } = await (await connectPc()).next('paired');
    await connectPc();
    expect((await dial(`Bearer ${token}`)).status).toBe(401);
  });

  it('does not let in anyone else', async () => {
    expect((await dial('')).status).toBe(401);
    expect((await dial(`Bearer ${'0'.repeat(64)}`)).status).toBe(401);
    expect((await dial(`Bearer ${KEY}`)).status).toBe(401);
    expect((await dial('Owner no', { 'x-relay-pair': '1' })).status).toBe(403);
    expect((await dial('Bearer x', { 'x-relay-pair': '1' })).status).toBe(401);
    expect((await dial(`Owner ${KEY}`, { origin: 'https://otra.example' })).status).toBe(403);
    expect((await dial(`Owner ${KEY}`, { 'x-relay-protocol': '9' })).status).toBe(400);
    expect((await fetchRelay('/device')).status).toBe(426);
  });
});
