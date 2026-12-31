# Transferencia Local

Aplicación personal y liviana de mensajería y transferencia de archivos en **red local (LAN/Wi-Fi)** para Windows y Android, sin cuentas de usuario, sin servidores en la nube y sin tráfico hacia internet, salvo que tú actives el [acceso remoto](#9-usar-el-chat-desde-claude-o-antigravity-acceso-remoto).

👉 **[Descargar última versión (Windows + Android)](https://github.com/Ingenico97/transferencia-local/releases/latest)**

> En pantallas angostas o celulares, GitHub oculta la barra lateral derecha de *Releases*: usa el enlace directo de arriba para descargar el `.zip` de Windows o el `.apk` de Android.

---

## Instalación rápida (sin herramientas de programación)

Instala la **misma versión en todos tus equipos**: los que tengan versiones distintas pueden no emparejarse entre sí.

### 1. Windows 10 / 11 (64 bits)
1. Descarga **`TransferenciaLocal-windows-x64.zip`** desde la [última versión en Releases](https://github.com/Ingenico97/transferencia-local/releases/latest).
2. Descomprime el `.zip` en una carpeta fija (por ejemplo `Documentos\Programas`) y abre **`TransferenciaLocal.exe`**. No necesita instalar nada más.
3. Si Windows muestra el aviso de **SmartScreen** (*"Windows protegió su PC"*), haz clic en **Más información → Ejecutar de todas formas**. Aparece porque el programa no lleva un certificado comercial pagado; se compila abiertamente en GitHub Actions y puedes comprobar su integridad con **`SHA256SUMS.txt`**.
4. Cuando Windows pregunte por el **Firewall**, deja marcada **Redes privadas** y pulsa **Permitir acceso**. Hay que permitir el *programa completo*: abrir solo un puerto no basta, porque el emparejamiento usa uno distinto cada vez.
5. Comprueba que tu Wi-Fi esté marcado como red **privada**: *Configuración → Red e Internet → Wi-Fi → Propiedades de tu red → Red privada*.

Si en el paso 4 pulsaste *Cancelar*, abre *Seguridad de Windows → Firewall y protección de red → Permitir una aplicación a través del firewall*, busca `TransferenciaLocal.exe` y marca **Privada**. Si mueves el programa a otra carpeta, Windows lo preguntará de nuevo.

Los archivos recibidos llegan directamente a **`Documentos\Transferencia local`**, o a la carpeta que elijas en **Ajustes**. Las fotos, videos, audios y documentos comunes se abren con un clic; cualquier otro tipo (programas, comprimidos, scripts) se muestra seleccionado en su carpeta para que decidas tú.

### 2. Android 10 o superior (celular y tablet, 64 o 32 bits)
1. Descarga **`TransferenciaLocal-android.apk`** en tu dispositivo desde la [última versión en Releases](https://github.com/Ingenico97/transferencia-local/releases/latest).
2. Abre el archivo para instalarlo (si Android lo pide, autoriza *"Instalar aplicaciones desconocidas"* para tu navegador o gestor de archivos). No necesitas cable USB ni Android Studio.

Los archivos recibidos llegan directamente a la carpeta **`Descargas`**.

> **¿Tenías la v0.1.0 en Android?** Desinstálala antes de instalar esta. Es solo esta vez: desde ahora la app lleva una firma permanente y las próximas versiones se instalan encima. Al desinstalar se borran el historial y los emparejamientos de ese dispositivo (los archivos en `Descargas` se quedan). Vuelve a emparejarlo y recibirá el historial que tengan tus otros equipos; en ellos, quita la entrada antigua de ese dispositivo.

### 3. Emparejar tus dispositivos (una sola vez)

> **Emparejar comparte todo el historial.** Los dos equipos se intercambian todos los mensajes y archivos anteriores, incluidos los que vinieron de otros equipos ya emparejados. Hazlo solo con equipos tuyos o de alguien de total confianza.

**PC con celular o tablet (recomendado, con código QR):**
1. Conecta ambos al **mismo Wi-Fi** y deja la app **abierta en los dos**.
2. En el PC pulsa **Emparejar** (si ya tienes equipos, entra a **Ajustes → Equipos → Agregar un equipo**). Aparece un código QR, que sirve por 60 segundos.
3. En Android toca **Emparejar un equipo** (o entra a **Ajustes → Equipos → Agregar un equipo**) **→ Escanear el código** y apunta al QR del PC. Solo Android puede escanear; un PC no.
4. Aparece un código de **6 dígitos** en ambas pantallas. Si es idéntico, pulsa **Coincide, emparejar** en los dos antes de 30 segundos.

**Android con Android:** en uno abre la misma pantalla, toca **Mostrar un código aquí → Mostrar el código** y escanéalo con el otro.

**PC con PC (código manual):** abre **Agregar un equipo** en los dos. En uno pulsa **¿No puedes escanear?** para ver su dirección y su código de 8 caracteres. En el otro pulsa **¿Es otro PC?** y escríbelos. Usa este modo solo si no puedes escanear el QR, y compara siempre los 6 dígitos.

Puedes conectar hasta **5 dispositivos** (4 pares por equipo). Para que 3 equipos se mantengan al día aunque uno esté apagado, empareja los 3 pares entre sí (`PC ↔ Celular`, `PC ↔ Tablet`, `Tablet ↔ Celular`).

### 4. Lo que conviene saber al usarla
- **La app puede quedarse conectada en segundo plano.** En Windows, al cerrar la ventana sigue junto al reloj; para cerrarla de verdad, haz clic derecho en su ícono y elige **Salir**. En Android muestra una notificación fija mientras está conectada. Las dos cosas se apagan en **Ajustes**; sin ellas, la sincronización ocurre solo con la app abierta y sigue donde quedó al volver.
- **Si Android deja de recibir con la pantalla apagada**, abre los ajustes de la app en Android y, en *Batería*, elige **Sin restricciones**. En los Samsung suele hacer falta.
- **Si no ves los avisos en Windows**, revisa *Configuración → Sistema → Notificaciones*. La app te lo dice en **Ajustes** cuando están apagadas.
- **Bajo cada mensaje tuyo ves si llegó:** *Enviando*, *Entregado*, *Entregado a 1 de 2*, *Pendiente* o *Envío interrumpido*, con **Reintentar** cuando hace falta. Los archivos muestran su avance y se pueden cancelar.
- **Al borrar eliges dónde:** *Solo en este equipo*, *En todos mis equipos* o *Elegir equipos*.
  - Si uno está apagado, lo borra cuando vuelve a conectarse, aunque el equipo que dio la orden ya no esté: los demás se la pasan. Un equipo solo obedece a los que emparejaste directamente con él, así que empareja todos entre sí. Una vez enviada, no se puede deshacer.
  - Lo borrado *en todos* tampoco llega a los equipos que emparejes después.
  - El borrado llega a los equipos con la v0.5.0 o posterior. Si uno tiene una versión anterior, la app te avisa y lo borra cuando lo actualices.
  - En **Ajustes → Equipos → Borrados pendientes** ves qué equipos faltan. **Quitar todos** limpia los avisos ya respondidos.
- **Borrar también el archivo** es opcional. En los otros equipos solo se borran archivos que la app recibió desde la v0.5.0, que siguen en la carpeta de recibidos y que nadie editó. En un PC van a la Papelera; en Android se borran para siempre. Los originales de quien los envió no se tocan. Si un archivo se conserva, la app te dice por qué.
- **Cualquier equipo emparejado puede borrar en los demás.** Empareja solo equipos tuyos o de total confianza.
- **Si perdiste un equipo, quítalo en cada uno de los otros,** en **Ajustes → Equipos**. *Quitar* solo afecta al equipo donde lo pulsas y no borra lo que el otro ya recibió. Si lo quitaste por error, vuelve a emparejarlo.
- **Si recibes un `.apk` en Android**, toca **Instalar**. La app te muestra quién lo envió, comprueba que el archivo no haya cambiado desde que llegó y Android te pide confirmarlo. La primera vez tienes que permitir *Instalar apps desconocidas* para esta app. En los Samsung, el *Bloqueador automático* puede impedirlo.
- **Si un archivo falla**, su tarjeta muestra el motivo y un botón **Reintentar**. La app deja siempre un mínimo de 512 MiB libres en el disco.
- **Si envías un archivo y luego lo modificas** antes de que el otro termine de descargarlo, el otro verá *"El archivo original cambió"*. Envíalo otra vez.

### 5. Si los equipos no se encuentran
- Revisa que ambos estén en el mismo Wi-Fi. Las redes de **invitados** y algunas de oficinas u hoteles impiden que los equipos se vean entre sí.
- Desactiva la **VPN** en ambos.
- En Windows, revisa el firewall y la red privada (pasos 4 y 5 de Windows).

### 6. Desinstalar
- **Windows:** borra la carpeta del programa. Tu historial, tus claves y tus emparejamientos quedan en `%LOCALAPPDATA%\TransferenciaLocal`; borra también esa carpeta si quieres eliminarlos.
- **Android:** desinstala la app; se borran su historial y sus claves. Los archivos de `Descargas` se conservan.

### 7. Usarla a tu gusto
- **Temas:** en **Ajustes → Apariencia** eliges tema claro, oscuro o el del sistema, y una paleta para el día y otra para la noche (Catppuccin, Dracula, Everforest, Gruvbox Material, Monokai, Nord, One, Tokyo Night, Solarized, Vesper y la original). También puedes ajustar tus propios colores. Se guarda en cada dispositivo.
- **Tamaño de lectura:** dos dedos sobre el chat en Android; `Ctrl` y la rueda, `Ctrl` `+`, `Ctrl` `−` o `Ctrl` `0` en Windows. El texto se reacomoda al ancho de la pantalla.
- **Buscar:** la lupa (o `Ctrl` `F`) busca en todo el historial, sin importar mayúsculas ni tildes, y puede mostrar solo enlaces o solo archivos.
- **Imágenes:** las PNG, JPEG, WebP, GIF, BMP y HEIC se ven en el chat (en Windows, las HEIC necesitan el lector de Microsoft). Tócalas para acercarte a un detalle o copiarlas.
- **Texto con formato:** se muestran títulos (`# `), listas (`- `), citas (`> `), `**negrita**`, `*cursiva*` y código entre acentos graves. Al copiar obtienes siempre el texto original.
- **Compartir desde Android:** en la galería, el navegador u otra app toca **Compartir → Transferencia Local**. Acepta texto, enlaces y varios archivos a la vez, y los envía directo al chat. De los archivos guarda una copia en `Descargas`.
- **Elegir varios mensajes:** en Android mantén presionado uno y toca los demás. En Windows usa clic derecho → **Seleccionar** o `Ctrl` clic, y `Shift` clic para marcar hasta otro mensaje. Arriba aparece lo que puedes hacer con todos:
  - **Copiar** los une en el orden del chat, sin hora ni remitente (`Ctrl` `C` en Windows).
  - **Borrar…** ofrece las mismas opciones que con uno solo (`Supr` en Windows). Al borrar varios, los archivos originales, los editados y los recibidos antes de la v0.5.0 se conservan siempre.
  - **Compartir** (solo en Android) los pasa a otra app, si son puros textos o puros archivos ya descargados, sin apps `.apk`.
- **Con un solo mensaje:** en Android, el menú `⋮` tiene *Abrir enlace*, *Instalar*, *Copiar imagen*, *Seleccionar texto* y lo demás. En Windows está en el clic derecho.
- **Enviar lo copiado:** el botón del portapapeles, junto a la caja de mensajes, envía de un toque el texto o enlace que tengas copiado.
- **En Windows:** pega con `Ctrl` `V` capturas y archivos copiados del Explorador, o arrástralos a la ventana; verás una vista previa antes de enviarlos. `Enter` envía, `Shift` `Enter` baja de línea y `Esc` cierra lo que esté abierto.
- **Nombres de los equipos:** haz clic en el nombre sobre un mensaje para ponerle un apodo, que solo se ve en ese equipo. El nombre propio se cambia en **Ajustes → Equipos** y lo ven todos.

### 8. Conectar otros programas del PC (puente local)
Otros programas de tu PC pueden enviar mensajes y archivos al chat y leer lo que respondes desde Android. Viene apagado.

1. En Windows abre **Ajustes → Otros programas de este PC** y activa **Permitir que otros programas usen el chat**. Si el puerto `41721` está ocupado, escribe otro.
2. Pulsa **Copiar token** (la contraseña del puente) y pégalo en el programa. También está en `%LOCALAPPDATA%\TransferenciaLocal\bridge_token`.
3. Si crees que alguien más lo tiene, pulsa **Cambiar token**: el anterior deja de servir de inmediato.

Ejemplo en PowerShell:

```powershell
$token = Get-Content "$env:LOCALAPPDATA\TransferenciaLocal\bridge_token"
$h = @{ Authorization = "Bearer $token" }
$url = "http://127.0.0.1:41721"

# Enviar un mensaje (en Windows PowerShell 5.1 hay que convertirlo a UTF-8 para no perder las tildes)
$body = [Text.Encoding]::UTF8.GetBytes((@{ text = "**Señal** de compra" } | ConvertTo-Json))
Invoke-RestMethod "$url/messages" -Method Post -Headers $h -ContentType "application/json" -Body $body

# Enviar una imagen
$body = [Text.Encoding]::UTF8.GetBytes((@{ path = "C:\graficos\eurusd.png"; caption = "EUR/USD" } | ConvertTo-Json))
Invoke-RestMethod "$url/files" -Method Post -Headers $h -ContentType "application/json" -Body $body

# Leer lo nuevo de un equipo Android
$android = (Invoke-RestMethod "$url/health" -Headers $h).peers[0]
$desde = $android.last_origin_seq   # guárdalo: es el punto desde donde seguir
$r = Invoke-RestMethod "$url/messages?origin_device=$($android.device_id)&after_origin_seq=$desde" -Headers $h
$desde = $r.next_after_origin_seq
```

El detalle de cada dirección, los errores y cómo consultar sin perder ni repetir mensajes está en [docs/designs/local_chat.md](docs/designs/local_chat.md#puente-local-http-en-127001).

### 9. Usar el chat desde Claude o Antigravity (acceso remoto)
Un asistente de internet puede ver qué equipos tienes conectados, enviarte mensajes y archivos al chat y sacar pantallazos de tu PC, aunque no estés frente a él. Viene apagado y necesita un *relevo*: un programa pequeño que instalas en tu propia cuenta gratis de Cloudflare. Cómo instalarlo está en [relay-worker/README.md](relay-worker/README.md).

1. En Windows abre **Ajustes → Asistentes** y activa **Permitir mis asistentes de internet**.
2. Escribe la dirección de tu relevo y tu clave única, y pulsa **Vincular este PC**. La clave se usa una vez y no se guarda.
3. Pulsa **Copiar dirección** y pégala en tu asistente al agregar un conector personalizado. Se abrirá una página: elige el nombre que llevarán sus mensajes, como `[Claude]`, y escribe la clave única.

4. Para que tu Android reciba también fuera de casa, pulsa en el PC **Vincular un Android**. En el Android entra a **Ajustes → Asistentes → Escanear el código del PC**. El código sirve una vez y vence a los 5 minutos.

Cada asistente se vincula una sola vez y después no vuelve a preguntar nada en el PC. En la misma sección ves cuándo se usó cada uno, el registro de lo que pidieron y el botón **Revocar**, que le corta el acceso de inmediato.

Qué puedes pedirle:

- **Un mensaje:** «Avísame por Transferencia Local cuando termines».
- **Un archivo de tu PC:** «Envíame `informe.pdf`». Solo busca en tu carpeta de archivos recibidos, y no puede ver la lista: dile el nombre exacto.
- **Un archivo que escriba él**, de hasta 1,5 MB. Queda marcado como llegado de internet.
- **Un pantallazo del PC:** llega a tus equipos y, si se lo pides, el asistente también ve una copia reducida. Puedes impedirlo con **Mostrarles los pantallazos que pidan**. Sale todo lo que esté a la vista, también contraseñas, y no se puede sacar con Windows bloqueado.

Los mensajes y los archivos que escribe el asistente llegan directo a cada equipo vinculado, en cualquier red y aunque el PC esté apagado. Si un equipo no está conectado, lo esperan cifrados hasta 7 días. Los pantallazos y los archivos de tu PC necesitan el PC encendido y con la app abierta (puede estar junto al reloj), y llegan al Android cuando está en el mismo Wi-Fi.

En el Android deja activado **Seguir conectado en segundo plano** y, en los ajustes de batería de Android, elige **Sin restricciones** para la app. Si no, puede recibir con retraso.

Al actualizar desde la v0.7, actualiza primero el relevo (`npx.cmd wrangler deploy`), después el PC y al final los Android. Los asistentes siguen vinculados.

---

## Privacidad y seguridad

- **100% independiente por instalación:** cada persona que descarga la app genera su propia base de datos vacía (`redb`), identificador único (`DeviceId`) y certificado autofirmado Ed25519/X.509. No existen claves compartidas ni datos del autor dentro del programa.
- **Aislado incluso en Wi-Fi compartido:** el canal de sincronización usa **mTLS con certificados fijados** sobre QUIC (`quinn` + `rustls`). Cualquier otro equipo en tu misma red (incluso si instala esta misma app) es rechazado en el *handshake* TLS salvo que tú actives el emparejamiento de 60 s y confirmes el código de 6 dígitos en tu pantalla. *(Por mDNS en la LAN solo se anuncia el nombre del equipo y el puerto UDP para descubrirse; nunca mensajes, nombres de archivos ni claves.)*
- **Cero nube y cero caché duplicado:** salvo lo que envíe un asistente por el acceso remoto, nada pasa por internet. Los mensajes se guardan solo localmente en `redb`, los archivos se verifican con `BLAKE3` en streaming (`64 KiB` por chunk) con reanudación `.part`, y en Android `allowBackup` está deshabilitado para no subir tu base ni claves a Google Drive.
- **Controles de seguridad incluidos:** saneamiento estricto de nombres de archivo contra *path traversal*, validación de enlaces (`http`/`https` únicamente), apertura directa en Windows solo para tipos de archivo seguros y marca de *archivo llegado desde otro equipo* (Mark of the Web) en todo lo recibido.
- **Puente local apagado por defecto:** si lo activas, atiende solo a programas de este mismo PC (`127.0.0.1`), nunca a la red ni a páginas web, y exige un token que solo tu usuario de Windows puede leer. Cualquier programa que tenga ese token puede leer todo el chat y enviar en tu nombre, incluidos archivos de tu PC.
- **Acceso remoto apagado por defecto:** si lo activas, el PC y los Android que vincules abren una conexión hacia tu propio relevo, sin abrir puertos. Los asistentes solo pueden ver los equipos, enviar mensajes y archivos, y sacar pantallazos; no pueden leer el chat ni tus archivos, salvo lo que se vea en un pantallazo. Lo que envían pasa por Cloudflare, que técnicamente podría verlo al llegar; lo que queda esperando a un equipo se guarda cifrado para él y se borra al entregarse, o a los 7 días. Quien tenga tu clave única puede vincular asistentes: guárdala en un gestor de contraseñas.
- **Código QR recomendado:** el QR lleva una clave aleatoria de 128 bits que autentica a los dos equipos. El código manual es más corto; está reforzado contra intentos de adivinarlo, pero su seguridad depende de que compares los 6 dígitos.

---

## Arquitectura

- **`crates/core-storage`**: base embebida ACID `redb` (100% Rust, sin C), log ordenado por UUIDv7/HLC, vector de versiones contiguo, saneamiento de rutas y streaming `BLAKE3`.
- **`crates/core-sync`**: transporte QUIC LAN-only (`quinn`), `rustls 0.23` (`ring`), descubrimiento `mdns-sd`, emparejamiento en puerto UDP efímero separado, sincronización delta acotada por bytes y transferencias reanudables con verificación de ventana final de 64 KiB.
- **`crates/core-relay`**: conexión con el relevo, compartida por Windows y Android: abre lo que espera cifrado y lo guarda en el historial.
- **`crates/desktop-app`**: interfaz nativa Windows en `egui`/`eframe`.
- **`relay-worker/`**: relevo opcional para el acceso remoto (TypeScript, Cloudflare Workers). No forma parte de las descargas.
- **`crates/core-ffi`**: puente UniFFI `0.28` (`arm64-v8a`, `armeabi-v7a` y `x86_64`, con alineación ELF de 16 KB en 64 bits).
- **`android/`**: aplicación Jetpack Compose con `MediaStore.Downloads`, CameraX/ZXing local, servicio en primer plano opcional (`connectedDevice` y `remoteMessaging`) y `FLAG_KEEP_SCREEN_ON` durante transferencias activas.

La especificación técnica completa está en [docs/designs/local_chat.md](docs/designs/local_chat.md).

---

## Compilación desde código fuente (desarrolladores)

### Escritorio (Windows)
```powershell
cargo run -p desktop-app --release
```

Regla opcional de Windows Defender Firewall para permitir conexiones entrantes en red privada:
```powershell
New-NetFirewallRule -DisplayName "Transferencia Local (UDP)" `
  -Direction Inbound -Protocol UDP `
  -Program "<ruta>\target\release\desktop-app.exe" `
  -Action Allow -Profile Private
```

### Android Studio
1. Instala **Android 16 (API 36)** y **NDK (Side by side)** desde Android Studio SDK Manager (más JDK 17 o 21 para Gradle `8.11.1`).
2. Compila las librerías Rust (`arm64-v8a`, `armeabi-v7a` y `x86_64`) y genera los bindings Kotlin:
   ```powershell
   powershell -ExecutionPolicy Bypass -File .\android\build-rust.ps1
   ```
3. Abre la carpeta `android/` en Android Studio, selecciona **Gradle JDK 21**, sincroniza Gradle y ejecuta **Run**.

### Publicar una versión
La versión se define en un solo lugar, `version` en [`Cargo.toml`](Cargo.toml); el `.exe` y el APK la toman de ahí.
1. Sube el número en `Cargo.toml`, ejecuta `cargo check` para actualizar `Cargo.lock` y sube ambos cambios.
2. Opcional: en GitHub, *Actions → Release → Run workflow* hace un ensayo completo que compila, prueba y firma **sin publicar**.
3. Crea y sube el tag `vX.Y.Z` con ese mismo número. Si no coincide con `Cargo.toml`, o si esa versión ya está publicada, el proceso se detiene sin tocar nada.

El APK se firma con los secretos `ANDROID_KEYSTORE_BASE64` y `ANDROID_KEYSTORE_PASSWORD` del repositorio (almacén PKCS12, alias `transferencia-local`). La firma nunca se guarda en el repositorio.

### Pruebas y auditoría de seguridad
```powershell
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo audit
osv-scanner scan source -r .
```

## Licencia

Distribuido bajo licencia [MIT](LICENSE).
