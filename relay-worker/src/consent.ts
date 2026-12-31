import type { ConsentDescription } from '@cloudflare/workers-oauth-provider';

/** Services whose domain is checked and that need no warning. */
const KNOWN: Record<string, string> = {
  'claude.ai': 'Claude',
  'chatgpt.com': 'ChatGPT',
  'antigravity.google': 'Antigravity',
};

export const MAX_LABEL = 24;

export function isKnownClient(clientId: string): boolean {
  try {
    return new URL(clientId).hostname in KNOWN;
  } catch {
    return false;
  }
}

/** A name that can go between brackets at the start of a message, or `null`. */
export function cleanLabel(text: string): string | null {
  const label = text.trim().replace(/\s+/g, ' ');
  return label.length <= MAX_LABEL && /^[\p{L}\p{N}][\p{L}\p{N} ._-]*$/u.test(label) ? label : null;
}

const escape = (value: string) => value.replace(/[&<>"']/g, (c) => `&#${c.charCodeAt(0)};`);

const STYLE = `
:root{color-scheme:light dark;font:17px/1.5 system-ui,sans-serif}
body{max-width:26rem;margin:0 auto;padding:2rem 1.25rem}
h1{font-size:1.35rem;line-height:1.25}
label{display:block;font-weight:600;margin-top:1.1rem}
input{box-sizing:border-box;width:100%;font:inherit;padding:.6rem;margin-top:.3rem}
small{display:block;opacity:.75}
button{font:inherit;font-weight:600;padding:.7rem 1.2rem;margin-top:1.5rem;width:100%}
.warn{border-left:4px solid #c60;padding:.1rem 0 .1rem .8rem}
.error{border-left:4px solid #c22;padding:.1rem 0 .1rem .8rem}`;

async function html(title: string, body: string, status: number): Promise<Response> {
  const digest = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(STYLE));
  const hash = btoa(String.fromCharCode(...new Uint8Array(digest)));
  return new Response(
    `<!doctype html><html lang="es"><meta charset="utf-8"><meta name="viewport" content="width=device-width">` +
      `<title>${escape(title)}</title><style>${STYLE}</style><body>${body}</body></html>`,
    {
      status,
      headers: {
        'content-type': 'text/html; charset=utf-8',
        'cache-control': 'no-store',
        'content-security-policy': `default-src 'none'; style-src 'sha256-${hash}'; frame-ancestors 'none'; base-uri 'none'`,
        'x-frame-options': 'DENY',
        'referrer-policy': 'no-referrer',
        'x-content-type-options': 'nosniff',
      },
    },
  );
}

/**
 * The key is asked for every time, so no other page can approve in the owner's name: there is no
 * session to take advantage of.
 */
export function consentPage(details: ConsentDescription, error?: string, label?: string, status = 200): Promise<Response> {
  const domain = details.clientDomain ?? '';
  const known = KNOWN[domain];
  const who = known ?? details.clientName;
  const warnings = [
    known
      ? ''
      : `<p class="warn">No es un asistente conocido. Dice llamarse «${escape(details.clientName)}»` +
        `${domain ? ` y viene de <strong>${escape(domain)}</strong>` : ' y nadie comprobó su nombre'}. ` +
        `Continúa solo si tú lo estás agregando ahora.</p>`,
    details.redirectIsLoopback
      ? '<p class="warn">El acceso se entregará a un programa de este equipo.</p>'
      : '',
  ].join('');
  return html(
    `Vincular ${who}`,
    `<h1>¿Vincular ${escape(who)} con tus equipos?</h1>
<p>Podrá ver qué equipos tienes conectados, enviar mensajes y archivos a tu chat y sacar pantallazos de tu PC, sin volver a preguntarte. No podrá leer el chat, salvo lo que se vea en un pantallazo.</p>
<p>El acceso se entrega a <strong>${escape(details.redirectHost)}</strong>.</p>
${warnings}${error ? `<p class="error" role="alert">${escape(error)}</p>` : ''}
<form method="post">
<label>Nombre en tus mensajes<input name="label" required maxlength="${MAX_LABEL}" autocomplete="off" value="${escape(label ?? known ?? '')}"></label>
<small>Aparecerá así: [${escape(label || known || 'Nombre')}]. Si ya hay uno igual de este servicio, lo reemplaza.</small>
<label>Clave única<input name="key" type="password" required autocomplete="current-password"></label>
<button>Vincular</button>
</form>
<p><small>Si no estabas agregando un asistente, cierra esta página.</small></p>`,
    status,
  );
}

export function messagePage(title: string, text: string, status: number): Promise<Response> {
  return html(title, `<h1>${escape(title)}</h1><p>${escape(text)}</p>`, status);
}
