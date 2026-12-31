import { describe, expect, it } from 'vitest';
import { networkOf } from '../src/owner';
import { CHATGPT, CLAUDE, KEY, ORIGIN, answer, approve, authorizePath, connectPc, dial, env, fetchRelay, inRelay, link, newIp, rpc, tokens, type Json, use } from './helpers';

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
    expect(text).toContain('¿Vincular Claude con tus equipos?');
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
    await inRelay((state) => {
      for (const s of state.getWebSockets()) s.serializeAttachment({ ...s.deserializeAttachment(), since: Date.now() - 80_000 });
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
