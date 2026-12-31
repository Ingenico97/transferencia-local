# Relevo de Transferencia Local

Programa opcional que permite a Claude o Antigravity enviar mensajes a tu chat. Funciona en tu propia cuenta de Cloudflare, con el plan gratis.

Lo que envían llega a todos tus equipos. Si alguno está apagado o sin internet, lo espera hasta 7 días, cifrado para que solo ese equipo pueda abrirlo. Se borra en cuanto lo tienen todos. Cloudflare podría verlo solo en el instante en que llega, antes de cifrarse.

## Instalarlo

Necesitas una cuenta de Cloudflare con el correo verificado y [Node.js](https://nodejs.org) 22 o posterior. En esta carpeta:

```powershell
npm.cmd ci
```

```powershell
npx.cmd wrangler login
```

```powershell
npx.cmd wrangler deploy
```

Al terminar muestra la dirección, parecida a `https://transferencia-local.<tu-subdominio>.workers.dev`.

Después configura tu clave única. Créala en tu gestor de contraseñas, con 24 caracteres o más y sin espacios ni tildes, y pégala cuando la pida:

```powershell
npx.cmd wrangler secret put OWNER_KEY
```

Sigue con los pasos de la [guía principal](../README.md#9-usar-el-chat-desde-claude-o-antigravity-acceso-remoto).

## Si algo pasa

- **Alguien más tiene tu clave:** repite `npx.cmd wrangler secret put OWNER_KEY` con otra y revoca en la app los asistentes que no reconozcas. Los demás siguen vinculados.
- **Quitarlo todo:** `npx.cmd wrangler delete`.
- **Se acabó la cuota gratis del día:** deja de responder hasta las 00:00 UTC. Nunca cobra por sí solo.

## Desarrollo

```powershell
npm.cmd test
```

```powershell
npm.cmd run check
```

`test/measure.mjs` usa durante un minuto un relevo de prueba, para saber si cabe en el tiempo que da el plan gratis. No lo uses con el tuyo: ocuparía el lugar de tu PC.

Para probarlo en este PC, crea `.dev.vars` con `OWNER_KEY=…` y usa `npm.cmd run dev`. La app acepta `http://localhost:8787`.
