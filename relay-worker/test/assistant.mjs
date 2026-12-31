/**
 * An assistant like the ones on the internet, for trying a relay made for that.
 *
 *     $env:OWNER_KEY = '…'; node test/assistant.mjs https://… link Nombre
 *     node test/assistant.mjs https://… <what `link` said> enviar_mensaje '{"texto":"hola"}'
 */
import { pathToFileURL } from 'node:url';

const CLIENT = 'https://claude.ai/oauth/mcp-oauth-client-metadata';

export async function linkAssistant(origin, key, label) {
  const { redirect_uris: [redirect] } = await (await fetch(CLIENT)).json();
  const verifier = Buffer.from(crypto.getRandomValues(new Uint8Array(48))).toString('base64url');
  const challenge = Buffer.from(await crypto.subtle.digest('SHA-256', Buffer.from(verifier))).toString('base64url');
  const query = new URLSearchParams({
    response_type: 'code', client_id: CLIENT, redirect_uri: redirect, code_challenge: challenge,
    code_challenge_method: 'S256', state: 'x', resource: `${origin}/mcp`,
  });
  const approved = await fetch(`${origin}/authorize?${query}`, {
    method: 'POST', redirect: 'manual', body: new URLSearchParams({ label, key }),
  });
  if (approved.status !== 302) throw new Error(`No se pudo vincular (${approved.status})`);
  const answer = await fetch(`${origin}/oauth/token`, {
    method: 'POST',
    body: new URLSearchParams({
      grant_type: 'authorization_code', code: new URL(approved.headers.get('location')).searchParams.get('code'),
      client_id: CLIENT, redirect_uri: redirect, code_verifier: verifier,
    }),
  });
  return (await answer.json()).access_token;
}

export async function use(origin, access, name, args) {
  const started = performance.now();
  const response = await fetch(`${origin}/mcp`, {
    method: 'POST',
    headers: {
      authorization: `Bearer ${access}`, 'content-type': 'application/json',
      accept: 'application/json, text/event-stream', 'mcp-protocol-version': '2025-11-25',
    },
    body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name, arguments: args } }),
  });
  const text = await response.text();
  const ok = response.ok && !text.includes('"isError":true') && text.includes('msg_id');
  if (!ok) console.log(`Falló ${name} (${response.status}): ${text.slice(0, 300)}`);
  return { name, ok, text, ms: performance.now() - started };
}

if (import.meta.url === pathToFileURL(process.argv[1]).href) {
  const [address, access, what, args] = process.argv.slice(2);
  const { origin } = new URL(address);
  if (access === 'link') {
    process.stdout.write(await linkAssistant(origin, process.env.OWNER_KEY, what));
  } else {
    const { ok, text } = await use(origin, access, what, JSON.parse(args));
    console.log(text);
    process.exitCode = ok ? 0 : 1;
  }
}
