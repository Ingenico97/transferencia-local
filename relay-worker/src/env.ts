import type { OAuthHelpers } from '@cloudflare/workers-oauth-provider';
import type { Relay } from './relay';

export interface Env {
  OAUTH_KV: KVNamespace;
  RELAY: DurableObjectNamespace<Relay>;
  OAUTH_PROVIDER: OAuthHelpers;
  /** The only password: links assistants and the PC. Set with `wrangler secret put OWNER_KEY`. */
  OWNER_KEY?: string;
}

/** There is a single owner, so a single object holds the connection of the PC. */
export function relayOf(env: Env): DurableObjectStub<Relay> {
  return env.RELAY.get(env.RELAY.idFromName('owner'));
}
