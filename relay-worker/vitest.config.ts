import { cloudflareTest } from '@cloudflare/vitest-plugin';
import { defineConfig } from 'vitest/config';

/** What the internet answers in the tests: who each assistant says it is. */
const CLIENTS: Record<string, { client_name: string; redirect_uris: string[] }> = {
  'https://claude.ai/oauth/client.json': {
    client_name: 'Claude',
    redirect_uris: ['https://claude.ai/api/mcp/auth_callback'],
  },
  'https://chatgpt.com/oauth/client.json': {
    client_name: 'ChatGPT',
    redirect_uris: ['https://chatgpt.com/connector_platform_oauth_redirect'],
  },
  'https://raro.example/client.json': {
    client_name: '<script>alert(1)</script>',
    redirect_uris: ['https://raro.example/cb'],
  },
};

export default defineConfig({
  plugins: [
    cloudflareTest({
      wrangler: { configPath: './wrangler.jsonc' },
      miniflare: {
        bindings: { OWNER_KEY: 'clave-de-prueba-0123456789abcdef' },
        outboundService(request: { url: string }) {
          const client = CLIENTS[request.url];
          return client
            ? Response.json({
                client_id: request.url,
                token_endpoint_auth_method: 'none',
                grant_types: ['authorization_code', 'refresh_token'],
                response_types: ['code'],
                ...client,
              })
            : new Response(null, { status: 404 });
        },
      } as never,
    }),
  ],
});
