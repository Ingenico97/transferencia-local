import {
  AuthorizationError,
  CimdFetchError,
  OAuthError,
  OAuthProvider,
} from '@cloudflare/workers-oauth-provider';
import { cleanLabel, consentPage, isKnownClient, MAX_LABEL, messagePage } from './consent';
import { relayOf, type Env } from './env';
import { serveMcp, warmUp } from './mcp';
import { checkOwnerKey, MIN_KEY_LENGTH, type KeyCheck } from './owner';

export { Relay } from './relay';

await warmUp();

const USER = 'owner';
const SCOPE = 'chat';
const YEAR = 365 * 24 * 3600;
/** The first one is the PC up to v0.7. */
const PROTOCOLS = ['1', '2'];
const MAX_FORM = 4 * 1024;

type Props = { assistantId: string };

const KEY_PROBLEMS: Record<Exclude<KeyCheck, 'ok'>, { status: number; text: string }> = {
  wrong: { status: 403, text: 'Esa no es la clave única.' },
  wait: { status: 429, text: 'Demasiados intentos. Espera diez minutos.' },
  not_configured: {
    status: 503,
    text: `Falta configurar la clave única en Cloudflare, de al menos ${MIN_KEY_LENGTH} caracteres y sin espacios ni tildes.`,
  },
};

const ipOf = (request: Request) => request.headers.get('cf-connecting-ip') ?? 'local';

const pages = {
  async fetch(request: Request, env: Env): Promise<Response> {
    const { pathname } = new URL(request.url);
    if (pathname === '/authorize') return authorize(request, env);
    if (pathname === '/device') return connectDevice(request, env);
    if (pathname === '/' && request.method === 'GET') {
      return messagePage('Transferencia Local', 'Este es un relevo privado. Aquí no hay nada que ver.', 200);
    }
    return new Response('No existe', { status: 404 });
  },
};

async function authorize(request: Request, env: Env): Promise<Response> {
  if (request.method !== 'GET' && request.method !== 'POST') return new Response(null, { status: 405 });
  try {
    // Both times from the address, so what was shown is what gets approved.
    const asked = await env.OAUTH_PROVIDER.parseAuthRequest(request);
    const details = await env.OAUTH_PROVIDER.describeConsent(asked);
    if (request.method === 'GET') return consentPage(details);

    if (Number(request.headers.get('content-length') ?? Infinity) > MAX_FORM) {
      return new Response(null, { status: 413 });
    }
    const form = await request.formData();
    const typed = String(form.get('label') ?? '').slice(0, MAX_LABEL);
    const label = cleanLabel(typed);
    if (!label) {
      return consentPage(details, 'Escribe un nombre de letras y números, sin corchetes.', typed, 400);
    }
    const check = await checkOwnerKey(env, String(form.get('key') ?? ''), ipOf(request));
    if (check !== 'ok') {
      return consentPage(details, KEY_PROBLEMS[check].text, label, KEY_PROBLEMS[check].status);
    }

    const relay = relayOf(env);
    const assistantId = await relay.linkAssistant(label, details.clientDomain ?? details.redirectHost);
    if (!assistantId) {
      return consentPage(details, 'Ya hay demasiados asistentes. Revoca alguno desde el PC.', label, 409);
    }
    try {
      const { redirectTo } = await env.OAUTH_PROVIDER.completeAuthorization({
        request: asked,
        userId: USER,
        metadata: { assistantId },
        scope: [SCOPE],
        props: { assistantId } satisfies Props,
      });
      return new Response(null, {
        status: 302,
        headers: { location: redirectTo, 'cache-control': 'no-store', 'referrer-policy': 'no-referrer' },
      });
    } catch (e) {
      await relay.unlinkAssistant(assistantId);
      throw e;
    }
  } catch (e) {
    if (e instanceof AuthorizationError && e.redirectTo) return Response.redirect(e.redirectTo, 302);
    if (e instanceof AuthorizationError || e instanceof CimdFetchError) {
      return messagePage('No se pudo vincular', 'La solicitud no es válida o caducó. Empieza de nuevo desde el asistente.', 400);
    }
    throw e;
  }
}

/**
 * The devices connect here with `Bearer <its own token>`. The first time, the PC does it with
 * `Owner <key>` and an Android with `Code <the one that the PC shows>`.
 */
async function connectDevice(request: Request, env: Env): Promise<Response> {
  if (request.headers.get('upgrade')?.toLowerCase() !== 'websocket') return new Response(null, { status: 426 });
  // Browsers always send it, and no web page has any business here.
  if (request.headers.has('origin')) return new Response(null, { status: 403 });
  const protocol = request.headers.get('x-relay-protocol') ?? '';
  if (!PROTOCOLS.includes(protocol)) return new Response(null, { status: 400 });

  const headers = new Headers({ upgrade: 'websocket', 'x-relay-protocol': protocol });
  const authorization = request.headers.get('authorization') ?? '';
  if (authorization.startsWith('Owner ')) {
    const check = await checkOwnerKey(env, authorization.slice('Owner '.length), ipOf(request));
    if (check !== 'ok') return new Response(null, { status: KEY_PROBLEMS[check].status });
    headers.set('x-relay-pair', '1');
  } else {
    headers.set('authorization', authorization);
  }
  return relayOf(env).fetch('https://relay/device', { headers });
}

const mcp = {
  async fetch(request: Request, env: Env, ctx: ExecutionContext): Promise<Response> {
    const { assistantId } = ctx.props as Props;
    const relay = relayOf(env);
    // The object is asked and not only the token, which can take a while to stop working.
    if (!(await relay.isLinked(assistantId))) {
      await forgetGrant(env, assistantId);
      return new Response(null, { status: 401, headers: { 'www-authenticate': 'Bearer error="invalid_token"' } });
    }
    return serveMcp(request, async (tool, args) => relay.call(assistantId, tool, args));
  },
};

async function forgetGrant(env: Env, assistantId: string): Promise<void> {
  let cursor: string | undefined;
  do {
    const page = await env.OAUTH_PROVIDER.listUserGrants(USER, { cursor });
    for (const grant of page.items) {
      if ((grant.metadata as Partial<Props> | undefined)?.assistantId === assistantId) {
        await env.OAUTH_PROVIDER.revokeGrant(grant.id, USER);
      }
    }
    cursor = page.cursor;
  } while (cursor);
}

/** One per address the Worker answers at, which is part of what the tokens are valid for. */
const providers = new Map<string, OAuthProvider<Env>>();

function providerFor(origin: string): OAuthProvider<Env> {
  let provider = providers.get(origin);
  if (!provider) {
    provider = new OAuthProvider<Env>({
      apiRoute: '/mcp',
      apiHandler: mcp as never,
      defaultHandler: pages as never,
      authorizeEndpoint: '/authorize',
      tokenEndpoint: '/oauth/token',
      scopesSupported: [SCOPE],
      requiredScopes: [SCOPE],
      resourceMetadata: { resource: `${origin}/mcp`, resource_name: 'Transferencia Local' },
      // Claude and ChatGPT identify themselves this way. Nobody can register anything here.
      clientIdMetadataDocumentEnabled: true,
      clientIdMetadataDocumentFallback: { eligible: isKnownClient },
      // Linking is done once: it lasts while the assistant is used at least once a year.
      refreshTokenTTL: YEAR,
      refreshTokenIdleTTL: YEAR,
      tokenExchangeCallback: async ({ props, env }) => {
        if (!(await relayOf(env).isLinked((props as Props).assistantId))) {
          throw new OAuthError('invalid_grant', { description: 'Revoked' });
        }
      },
    });
    providers.set(origin, provider);
  }
  return provider;
}

export default {
  async fetch(request: Request, env: Env, ctx: ExecutionContext): Promise<Response> {
    const url = new URL(request.url);
    // The assistants call from their servers. Only a web page sends an origin.
    if (/^\/mcp(\/|$)/.test(url.pathname) && request.headers.has('origin') && request.headers.get('origin') !== url.origin) {
      return new Response(null, { status: 403 });
    }
    return providerFor(url.origin).fetch(request, env, ctx);
  },
} satisfies ExportedHandler<Env>;
