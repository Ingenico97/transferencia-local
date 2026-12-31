/**
 * Uses a relay for about a minute the way the assistants and the devices do, to see whether it fits
 * in the time that the free plan gives. Only for a relay made to try things: it links a false PC
 * in the place of the real one.
 *
 *     $env:OWNER_KEY = '…'; node test/measure.mjs https://… [events of `wrangler tail --format json`]
 */
import { readFileSync } from 'node:fs';
import { linkAssistant, use } from './assistant.mjs';

const [address, events] = process.argv.slice(2);
const key = process.env.OWNER_KEY;
if (!address || !key) throw new Error('Falta la dirección o OWNER_KEY');
const origin = new URL(address).origin;
if (/^https:\/\/transferencia-local\./.test(origin)) throw new Error('Ese es el relevo de verdad');

const FILE = Buffer.alloc(1536 * 1024, 'medida ').toString('base64');
/** The relay takes 40 calls each minute, 5 of them files for each assistant. */
const ASSISTANTS = 4;
const ROUNDS = 5;
const EVERY = 10_000;

const b64 = (bytes) => Buffer.from(bytes).toString('base64');
const pause = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

/** Confirms everything it gets, without looking at it. */
async function connectDevice(name, authorization) {
  const socket = new WebSocket(`${origin.replace('http', 'ws')}/device`, {
    headers: { authorization, 'x-relay-protocol': '2' },
  });
  socket.binaryType = 'arraybuffer';
  const device = { socket, items: 0, code: null };
  const pair = await crypto.subtle.generateKey({ name: 'X25519' }, false, ['deriveBits']);
  const publicKey = b64(await crypto.subtle.exportKey('raw', pair.publicKey));
  const say = (message) => socket.send(JSON.stringify(message));
  await new Promise((resolve, reject) => {
    socket.onerror = () => reject(new Error(`${name} no se pudo conectar`));
    socket.onclose = (e) => console.log(`${name}: conexión cerrada (${e.code})`);
    socket.onmessage = ({ data }) => {
      if (typeof data !== 'string') {
        const length = new DataView(data).getUint32(0);
        device.items++;
        say({ type: 'ack', seq: JSON.parse(Buffer.from(data, 4, length)).seq });
        return;
      }
      const said = JSON.parse(data);
      if (said.type === 'welcome') say({ type: 'hello', name, public_key: publicKey, have: 0, except: [] });
      if (said.type === 'marks') say({ type: 'ack', seq: said.items.at(-1).seq });
      if (said.type === 'devices') resolve();
      if (said.type === 'code') device.code?.(said.code);
    };
  });
  device.newCode = () => new Promise((resolve) => {
    device.code = resolve;
    say({ type: 'new_code' });
  });
  return device;
}

const summary = (values) => {
  const sorted = values.toSorted((a, b) => a - b);
  const at = (part) => Math.round(sorted[Math.min(sorted.length - 1, Math.floor(sorted.length * part))]);
  return `${values.length} veces, mediana ${at(0.5)} ms, 95 % ${at(0.95)} ms, máximo ${at(1)} ms`;
};

const pc = await connectDevice('PC de medida', `Owner ${key}`);
const android = await connectDevice('Android de medida', `Code ${await pc.newCode()}`);
const assistants = [];
for (let i = 0; i < ASSISTANTS; i++) assistants.push(await linkAssistant(origin, key, `Medida ${i + 1}`));

const calls = [];
for (let round = 0; round < ROUNDS; round++) {
  const next = pause(EVERY);
  for (const access of assistants) {
    calls.push(await use(origin, access, 'enviar_mensaje', { texto: `Medida ${round}` }));
    calls.push(await use(origin, access, 'enviar_archivo', { modo: 'contenido_nube', nombre: 'medida.bin', contenido_base64: FILE }));
  }
  if (round < ROUNDS - 1) await next;
}
await pause(3000);
const failed = calls.filter((c) => !c.ok).length;
console.log(`Llamadas: ${calls.length}, fallidas: ${failed}`);
console.log(`Recibidos: PC ${pc.items}, Android ${android.items}`);
for (const name of ['enviar_mensaje', 'enviar_archivo']) {
  console.log(`Espera de ${name}: ${summary(calls.filter((c) => c.name === name).map((c) => c.ms))}`);
}
pc.socket.close();
android.socket.close();

if (events) {
  await pause(5000);
  // One JSON after another, each on several lines.
  const all = readFileSync(events, 'utf8').split(/\r?\n(?=\{)/).flatMap((text) => {
    try {
      return [JSON.parse(text)];
    } catch {
      return [];
    }
  });
  const groups = Object.groupBy(all, (e) => {
    const what = e.event?.request ? new URL(e.event.request.url).pathname : (e.event?.rpcMethod ?? Object.keys(e.event ?? {})[0] ?? '?');
    return `${e.executionModel === 'durableObject' ? 'Objeto' : 'Worker'} ${what}`;
  });
  for (const [what, some] of Object.entries(groups)) {
    const cut = some.filter((e) => e.outcome !== 'ok').map((e) => e.outcome);
    console.log(`Proceso de ${what}: ${summary(some.map((e) => e.cpuTime ?? 0))}${cut.length ? `; cortes: ${cut}` : ''}`);
  }
}
process.exit(failed ? 1 : 0);
