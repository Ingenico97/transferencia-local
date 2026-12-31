import { createMcpHandler, McpServer, type CallToolResult } from '@modelcontextprotocol/server';
import { z } from 'zod';
import type { CallResult, Tool } from './relay';

/** The chat takes up to 65536 bytes, with the assistant's label included. */
export const MAX_TEXT_BYTES = 65_000;
/** A text of that size in which every character is written escaped. */
const MAX_BODY = 512 * 1024;

type Call = (tool: Tool, args: Record<string, unknown>) => Promise<CallResult>;

const NOTHING = z.object({});
const MESSAGE = z.object({
  texto: z
    .string()
    .describe('Texto del mensaje. Admite Markdown. Máximo 65 000 bytes.')
    .refine((t) => t.trim().length > 0, 'El texto está vacío')
    .refine((t) => new TextEncoder().encode(t).length <= MAX_TEXT_BYTES, 'El texto supera los 65 000 bytes'),
});

function say(text: string, isError = false): CallToolResult {
  return { content: [{ type: 'text', text }], isError };
}

function toResult(result: CallResult, offline: () => CallToolResult): CallToolResult {
  switch (result.status) {
    case 'ok':
      return say(JSON.stringify(result.data));
    case 'failed':
      return say(result.message, true);
    case 'offline':
      return offline();
    case 'limited':
      return say(`Demasiadas llamadas seguidas. Espera ${result.retry_after_s} segundos.`, true);
    case 'unknown':
      return say(
        'El PC no respondió a tiempo. Puede que sí lo haya hecho: no lo repitas sin preguntar antes a la persona.',
        true,
      );
    case 'unlinked':
      return say('El acceso de este asistente fue revocado.', true);
  }
}

function buildServer(call: Call): McpServer {
  const server = new McpServer(
    { name: 'transferencia-local', title: 'Transferencia Local', version: '0.7.0' },
    {
      instructions:
        'Envía mensajes al chat privado de la persona, que ve en su PC y en sus equipos Android. ' +
        'Todo lo enviado llega a todos sus equipos emparejados; no se puede elegir uno.',
    },
  );
  server.registerTool(
    'listar_equipos',
    {
      title: 'Listar equipos',
      description: 'Dice si el PC está conectado y qué equipos emparejados están ahora en su red.',
      inputSchema: NOTHING,
      annotations: { readOnlyHint: true, openWorldHint: false },
    },
    async () =>
      toResult(await call('listar_equipos', {}), () =>
        say(JSON.stringify({ pc: { en_linea: false }, equipos: [] })),
      ),
  );
  server.registerTool(
    'enviar_mensaje',
    {
      title: 'Enviar mensaje',
      description:
        'Envía un mensaje de texto al chat de la persona. Lleva delante el nombre de este asistente: no lo escribas tú.',
      inputSchema: MESSAGE,
      annotations: { readOnlyHint: false, destructiveHint: false, idempotentHint: false, openWorldHint: false },
    },
    async ({ texto }) =>
      toResult(await call('enviar_mensaje', { texto }), () =>
        say('El PC está apagado, suspendido o sin internet. El mensaje no se envió.', true),
      ),
  );
  return server;
}

/** Answer one request. Without sessions: `GET /mcp` gets a 405 and nothing stays open. */
export function serveMcp(request: Request, call: Call): Promise<Response> {
  return createMcpHandler(() => buildServer(call), {
    maxRequestBodySize: MAX_BODY,
    onerror: () => {},
  }).fetch(request);
}
