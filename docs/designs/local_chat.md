# Transferencia Local: Chat Personal P2P en Red Local

*   **Author:** Ingenico97
*   **Status:** Approved
*   **Date:** 2026-12-22 (última actualización: 2026-12-26, v0.6.2). Las secciones finales, desde «Cambios de la v0.3.0», describen lo que cambió después y mandan sobre el resto.

--------------------------------------------------------------------------------

## Overview

**Transferencia Local** es una aplicación personal de mensajería y transferencia de archivos diseñada para tres dispositivos del mismo dueño: un computador con Windows 10/11, una tablet Android (API 29+) y un celular Android (API 29+). Mantiene un único hilo cronológico ("chat conmigo mismo") sincronizado sobre red local (LAN/Wi-Fi), sin cuentas de usuario, sin servidores en la nube y sin tráfico hacia internet en tiempo de ejecución, salvo que la persona active el [acceso remoto](#acceso-remoto-mcp-a-través-de-un-relevo-propio) (v0.7.0).

El núcleo de metadatos, verificación de integridad y red reside en crates Rust compartidos (`core-storage` y `core-sync`). La interfaz de escritorio corre como aplicación nativa en Rust (`egui`/`eframe`) y la interfaz móvil en Android usa Jetpack Compose conectado al núcleo mediante `core-ffi` (UniFFI y `cargo-ndk`). Los archivos enviados no se almacenan dentro de la base de datos: los archivos recibidos se entregan directamente en carpetas del usuario (`Transferencia local` dentro de la carpeta Documentos del sistema en Windows y `Descargas` vía `MediaStore.Downloads` en Android).

## The Problem

Usar WhatsApp u otras aplicaciones comerciales de mensajería para enviarse enlaces, notas y archivos entre equipos propios presenta cuatro limitaciones:

1.  **Dependencia externa y exposición de datos:** cada mensaje y archivo atraviesa servidores de terceros y requiere mantener sesiones de cuenta activas.
2.  **Compresión y duplicación opaca:** las aplicaciones de mensajería recomprimen imágenes o videos por defecto y guardan copias ocultas en directorios privados difíciles de administrar.
3.  **Sobrecarga innecesaria:** los clientes comerciales incluyen módulos para grupos, llamadas, estados y cifrado multiusuario que no se utilizan en un entorno de tres equipos propios.
4.  **Falta de buzón unificado:** los archivos recibidos quedan dentro del almacenamiento interno de la app en lugar de publicarse directamente en `Descargas` o en una carpeta única de `Documentos`.

La solución propuesta emplea un log cronológico en `redb` (base embebida ACID en Rust, sin dependencias C) y un canal P2P directo en red local usando QUIC (`quinn`), descubrimiento `mDNS` (`mdns-sd`) y autenticación mutua por certificados TLS fijados entre los equipos emparejados.

## Goals

1.  **Sincronización LAN-only entre tres dispositivos:** mantener un único hilo cronológico de texto, enlaces y metadatos de archivos entre el computador Windows, la tablet Android y el celular Android usando únicamente la red local, sin tráfico saliente hacia internet ni *relays* externos.
2.  **Entrega directa en carpetas del usuario sin caché persistente:** no guardar contenido binario de archivos en `redb`. Publicar cada archivo recibido en la carpeta `Transferencia local` (Documentos en Windows) o en `Descargas` vía `MediaStore.Downloads` (Android), eliminando el archivo temporal al finalizar.
3.  **Transferencia por streaming con memoria acotada y verificación `BLAKE3`:** transferir archivos en fragmentos de 64 KiB con reanudación por *offset* sobre archivos parciales (`.part`), acotando tanto buffers de aplicación como ventanas de flujo QUIC (`<= 2 MiB` de memoria activa por transferencia) y publicando el archivo final únicamente tras confirmar que su hash `BLAKE3` completo coincide con el metadato recibido.
4.  **Autenticación por certificados fijados sin confiar en la red Wi-Fi:** fijar certificados TLS autofirmados Ed25519/X.509 mediante un emparejamiento inicial de un solo uso con código QR (o modo manual corto por dirección/mDNS con confirmación visual mutua). El endpoint principal de sincronización rechaza en el *handshake* mTLS cualquier certificado no autorizado en todo momento.
5.  **Convergencia delta independiente del reloj cuando el tercer equipo está apagado:** permitir que dos dispositivos intercambien mensajes mientras el tercero está desconectado, y que el tercero obtenga los registros faltantes al reconectarse a la LAN usando secuencias monótonas por dispositivo de origen.
6.  **Arquitectura modular en paralelo:** separar el repositorio en cuatro crates (`core-storage`, `core-sync`, `core-ffi`, `desktop-app`) y el módulo móvil `android/`, permitiendo desarrollo paralelo e independiente para Windows y Android Studio.

## Non-Goals

*   Cuentas de usuario, autenticación por servidor, sincronización por datos móviles, *NAT hole-punching* o *relays* públicos (se excluye `iroh` y sus servicios de retransmisión).
*   Edición de mensajes. El borrado remoto existe desde la v0.5.0 (ver «Borrado sincronizado»).
*   Cachés ocultos persistentes para seguir sirviendo archivos después de que el usuario los haya movido o borrado de `Descargas` o de `Documentos\Transferencia local`.
*   ~~Servicio en segundo plano en Android~~: existe desde la v0.3.0 y se puede apagar en Ajustes (ver «Cambios de la v0.3.0»).
*   Protocolos de *ratcheting* o *post-compromise security* tipo Double Ratchet (mTLS con certificados fijados sobre QUIC cubre autenticación mutua y confidencialidad de transporte).
*   Distribución pública, tiendas de aplicaciones o soporte para macOS, Linux o iOS en v1.

## Critical User Journeys (CUJs)

### CUJ 1: Emparejamiento inicial (QR y respaldo manual corto)

*   **Given:** dos dispositivos sin emparejar están en la misma red Wi-Fi local y cada uno generó su par Ed25519 y certificado X.509 autofirmado en el primer arranque.
*   **When:** en el anfitrión (A) el usuario abre la ventana de emparejamiento (60 s), que levanta un puerto UDP efímero separado y muestra un QR, su dirección `IP:puerto` y un código manual corto de 8 caracteres. En el equipo B el usuario escanea el QR (o selecciona A por mDNS / ingresa `IP:puerto` y el código manual). Ambos muestran el mismo código numérico de verificación de 6 dígitos vinculado a la sesión TLS, junto con el aviso de que compartirán el historial completo, y el usuario confirma en ambos.
*   **Then:** ambos equipos guardan el certificado, la huella SHA-256 y la dirección usada en `trusted_peers` (de modo que se conectan aunque el router filtre mDNS), el puerto efímero de emparejamiento se cierra, y se establece la sesión mTLS normal en el canal principal.

### CUJ 2: Envío y recepción de texto entre equipos conectados

*   **Given:** dos o tres dispositivos emparejados están abiertos en la misma LAN.
*   **When:** el usuario envía un mensaje de texto desde cualquiera de los equipos.
*   **Then:** el emisor persiste el registro en `redb`, lo difunde por el canal de control QUIC a los pares conectados y los receptores lo muestran en orden cronológico.

### CUJ 3: Apertura segura de enlaces

*   **Given:** el hilo muestra un mensaje que contiene un enlace.
*   **When:** el usuario hace clic o toca el enlace.
*   **Then:** la aplicación analiza la URL con un parser estricto, verifica que el esquema sea exclusivamente `http` o `https` con host válido y sin caracteres de control, y la abre mediante el manejador del sistema sin interpolación de shell. Cualquier otro esquema (`file:`, `javascript:`, `cmd:`, `ms-*`) permanece como texto plano no clicable.

### CUJ 4: Transferencia de archivo con deduplicación y buzón único

*   **Given:** el computador y un dispositivo Android están emparejados y en línea.
*   **When:** el usuario arrastra un archivo (o pega una imagen desde el portapapeles) en el computador, o elige un archivo en Android con el selector del sistema (`OpenDocument`).
*   **Then:** el emisor calcula el hash `BLAKE3` en streaming sin cargar el archivo completo en RAM, registra el metadato en `redb` y notifica a los pares. Cada receptor verifica primero si ya posee un archivo local con ese hash y tamaño; si no lo tiene, descarga los fragmentos a un archivo `.part`, valida el `BLAKE3` completo y lo publica en `Transferencia local` (Windows) o `Descargas` vía `MediaStore.Downloads` (Android) sin sobrescribir archivos existentes.

### CUJ 5: Reanudación de transferencias largas en Android

*   **Given:** una descarga o subida de un archivo de gran tamaño (por ejemplo, un video de 1 GiB) está activa en un dispositivo Android abierto en primer plano.
*   **When:**
    *   *Caso descarga en Android:* la app pasa a segundo plano tras vencer el periodo de gracia o se corta el Wi-Fi; el socket se cierra conservando el `.part` en `filesDir/staging`. Al reabrir la app en la LAN, el receptor solicita continuar desde el *offset* escrito enviando el hash de la ventana final de 64 KiB.
    *   *Caso subida desde Android:* la conexión se interrumpe mientras el escritorio conserva su `.part`; al reconectarse Android en primer plano, el escritorio pide reanudar desde su *offset* y Android vuelve a servir el archivo desde su URI persistida.
*   **Then:** mientras hay al menos una transferencia activa la ventana Android mantiene `FLAG_KEEP_SCREEN_ON`; al llegar a cero transferencias activas se desactiva. Al completar la transferencia se valida el `BLAKE3` completo, se publica el archivo y se borra el `.part`.

### CUJ 6: Convergencia cuando el tercer dispositivo estuvo apagado

*   **Given:** el equipo C está apagado mientras A y B intercambian múltiples mensajes de texto y archivos.
*   **When:** C se enciende y abre la aplicación en la misma LAN.
*   **Then:** se establece una única sesión mTLS (con regla determinista de desempate si ambos inician conexión simultáneamente), se intercambian vectores de versiones y se transmiten en lotes acotados por tamaño únicamente los registros faltantes. C intenta descargar los adjuntos desde los pares en línea.

### CUJ 7: Archivo movido o borrado antes de que el tercer equipo lo descargue

*   **Given:** A envió un archivo a B; antes de que C se conecte, el usuario movió o borró el archivo en los buzones de A y B.
*   **When:** C recibe el metadato del adjunto y consulta a A y B (si alguno está fuera de línea, mantiene el seguimiento en memoria hasta que aparezca).
*   **Then:** cuando todos los pares conocidos responden que el archivo no está disponible, el mensaje permanece en el historial de C con estado "Archivo no disponible en el origen", sin errores críticos ni bucles infinitos de reintento, y ofrece un botón manual de reintento por si un par recupera el archivo después.

### CUJ 8: Rechazo de equipo no autorizado en Wi-Fi compartido

*   **Given:** un dispositivo no emparejado comparte la misma red Wi-Fi.
*   **When:** intenta abrir una conexión hacia el puerto UDP principal de la aplicación.
*   **Then:** el *handshake* mTLS rechaza el certificado porque su huella SHA-256 no existe en `trusted_peers`, antes de leer bytes de aplicación.

### CUJ 9: Nombre de archivo malicioso enviado por un par

*   **Given:** un metadato de archivo recibido contiene secuencias de escape de ruta (`../../script.exe`), rutas absolutas, caracteres Unicode bidireccionales o nombres reservados de Windows (`CON.txt`, `CONIN$`).
*   **When:** el receptor procesa el metadato antes de publicar el archivo.
*   **Then:** el receptor vuelve a sanear `original_name` localmente (nunca confía en `sanitized_name` remoto) y verifica que la ruta final pertenezca estrictamente al directorio buzón antes de escribir o renombrar.

## Technical Plan (Architecture)

El diseño agrupa la lógica de dominio y red en crates Rust compartidos, delegando únicamente la publicación final del archivo, el acceso a URIs Android y la UI a adaptadores de plataforma:

```text
+----------------------------------+     +----------------------------------------+
|  Escritorio (Windows 10/11)      |     |  Android (API 29+, Celular y Tablet)   |
|  desktop-app (egui / eframe)     |     |  Jetpack Compose + CameraX / ZXing     |
|  - Chat, DnD, portapapeles, QR   |     |  - Chat, OpenDocument, QR, reintento,  |
|  - Revocar par, reintentar blob  |     |    revocar par, FLAG_KEEP_SCREEN_ON    |
|  - DesktopBlobSink               |     |  - ProcessLifecycleOwner (+20s gracia) |
|    -> Documentos\Transferencia   |     |  - MediaStoreBlobSink                  |
|       local                      |     |    -> MediaStore.Downloads             |
+----------------+-----------------+     +--------------------+-------------------+
                 |                                            | UniFFI (cargo-ndk)
                 |                                            v
                 |                        +-------------------+-------------------+
                 |                        |  core-ffi (Rust cdylib, Tokio -> Kt)  |
                 |                        |  - PlatformBlobSink (OwnedFd/chunk)   |
                 |                        +-------------------+-------------------+
                 |                                            |
                 +----------------------+---------------------+
                                        v
                 +----------------------+---------------------+
                 |  core-sync (Rust + Tokio)                  |
                 |  - Trait unificado BlobSink                |
                 |  - quinn (QUIC UDP LAN-only, windows cap)  |
                 |  - rustls 0.23 (ring, pinned mTLS)         |
                 |  - Endpoint efímero separado p/ pairing    |
                 |  - mdns-sd (_localchat._udp.local.)        |
                 |  - Sync delta (bytes budget, contiguo)     |
                 |  - Streaming .part + ventana 64 KiB        |
                 +----------------------+---------------------+
                                        |
                                        v
                 +----------------------+---------------------+
                 |  core-storage (Rust síncrono)              |
                 |  - redb (ACID embebido, cero C)            |
                 |  - postcard + versión DB (1u32)            |
                 |  - Índice UUIDv7 + (origin_device, seq)    |
                 |  - Hashing BLAKE3 incremental + sanitizer  |
                 +--------------------------------------------+
```

### Modelo de Datos y Almacenamiento

*   **Base embebida (`redb`):** almacena configuración local, identidad del dispositivo, pares confiables (`trusted_peers`), pares revocados (`revoked_peers`), log *append-only* de mensajes, índice delta `(origin_device, origin_seq)`, vector de versiones dinámico e índice local de archivos (`blake3` hacia localizador).
*   **Orden visual vs. consistencia delta:** cada mensaje tiene clave primaria UUIDv7 para el orden cronológico visual (sembrada con reloj lógico híbrido `max(wall_ms, max_seen_peer_ms)` para mantener orden causal ante desfases). `created_at_ms`, la fecha que se muestra, es siempre el reloj real del equipo que escribe: un par con el reloj adelantado no altera la fecha de los mensajes locales. Las marcas remotas más de `MAX_HLC_AHEAD_MS` en el futuro no mueven el reloj lógico. La sincronización delta depende exclusivamente de secuencias monótonas `(origin_device, origin_seq)` mediante un vector de versiones dinámico (`BTreeMap<DeviceId, u64>`), que conserva orígenes históricos incluso si un equipo fue reemplazado.
*   **Serialización binaria versionada:** los registros usan `postcard` con verificación de ausencia de bytes sobrantes; el esquema completo de base de datos se versiona una sola vez en `meta["db_schema_version"]`.
*   **Sin binarios en `redb`:** los adjuntos guardan únicamente metadatos (`original_name`, `sanitized_name`, `size_bytes`, `mime_type`, `blake3`, `caption`).

### Ciclo de Vida de Archivos, Reanudación y Deduplicación

*   **Sin caché persistente tras la entrega:** una vez validado y publicado, cada archivo recibido existe solo en el buzón del usuario (`Transferencia local` en Windows o `Descargas` en Android). Los archivos enviados desde Windows referencian su ruta original sin duplicarse; los enviados desde Android referencian su `content://` URI persistida mediante `takePersistableUriPermission` (si el proveedor no soporta permiso persistente, la app advierte que el archivo dejará de estar servible tras reiniciar).
*   **Zona temporal `.part` gestionada por Rust:** los archivos en descarga se escriben en fragmentos de 64 KiB dentro de un directorio privado no sujeto a limpieza automática del sistema operativo (`%LOCALAPPDATA%\TransferenciaLocal\staging` en Windows; `filesDir/staging` en Android, evitando `cacheDir`). Se verifica antes de descargar, y otra vez cada 16 MiB, que tras guardar el archivo queden al menos `DISK_RESERVE_BYTES` (512 MiB) libres en el staging y en el buzón, para que un par no pueda llenar el disco, y se mantiene un bloqueo por `blake3` para evitar escrituras simultáneas desde dos pares sobre el mismo `.part`. Los archivos `.part` huérfanos mayores a 7 días se eliminan al arrancar.
*   **Reanudación con validación en O(1):** al reanudar desde `offset > 0`, el receptor envía el hash `BLAKE3` de la **ventana final de 64 KiB** (`[offset - 64 KiB .. offset]`). El emisor valida `total_size` y ese bloque final en tiempo constante sin releer gigabytes en cada reconexión. Ante desajuste de ventana o tamaño, el receptor reinicia el `.part` (máximo 2 reinicios automáticos). Antes de publicar el archivo final sigue siendo obligatorio validar el hash `BLAKE3` **completo**.
*   **Archivo original modificado:** si el emisor detecta que el archivo ya no coincide con lo anunciado, o el `BLAKE3` final no coincide aun descargando desde cero, el estado pasa a `SourceChanged` ("El archivo original cambió"), sin reintentos automáticos.
*   **Errores y reintentos:** un fallo local (disco lleno, permisos, publicación) se muestra en la tarjeta del archivo con botón "Reintentar" y se reintenta solo a los 15 s, 60 s y luego cada 300 s; un fallo de red, con espera creciente hasta 60 s. Hay una sola tarea de descarga por `blake3`, que continúa de inmediato al reconectar.
*   **Publicación por plataforma (adaptadores):**
    *   *Windows (`DesktopBlobSink`):* usa creación sin sobrescritura y verificación de ruta canónica padre del buzón resuelto vía `dirs::document_dir()`. Si el staging y `Transferencia local` están en volúmenes distintos (o bajo redirección de OneDrive), copia hacia un archivo temporal dentro de la carpeta destino, verifica `BLAKE3`, hace `fsync` y renombra de forma atómica con reintento ante bloqueos transitorios de sincronización.
    *   *Android (`MediaStoreBlobSink`):* crea una fila en `MediaStore.Downloads` con `RELATIVE_PATH = Environment.DIRECTORY_DOWNLOADS` e `IS_PENDING = 1`, copia el archivo validado desde el staging, cierra el stream y cambia `IS_PENDING = 0` para que el archivo no sea visible en `Descargas` hasta completar la copia. Si falla la copia, elimina la fila pendiente. Durante esa publicación coexisten temporalmente el `.part` y la copia final (pico `2×` que se libera al borrar el `.part`).
    *   *Lectura saliente en Android sin copia completa:* Kotlin entrega un descriptor de archivo de solo lectura (`OwnedFd`) para streaming directo desde Rust; solo si el proveedor no es *seekable* se usa un callback de lectura por fragmentos de 64 KiB.
*   **Deduplicación y disponibilidad por par:** antes de pedir bytes por red, el receptor comprueba si el `blake3` ya existe localmente con igual tamaño. Si un par responde `Unavailable`, el motor registra el fallo por `(blake3, device_id)` en memoria para la sesión actual sin bloquear descargas desde otros pares; solo marca `UnavailableAtSource` cuando todos los pares conocidos reportan ausencia. Un par que todavía está descargando el archivo responde `NotYet` y, al completarlo, avisa con `BlobAvailable`, de modo que el tercer equipo lo descarga en ese momento.

### Red, Descubrimiento y Seguridad

*   **Transporte LAN-only (`quinn`):** el endpoint principal (`localchat/3`, compatible con `localchat/2` y con `localchat/1` de la v0.1.0) escucha en el puerto UDP `41720` (con respaldo a puerto efímero si está ocupado), filtrando interfaces LAN privadas al anunciar su dirección. El flujo QUIC acota ventanas de recepción y envío para respetar el límite de memoria activa (`<= 2 MiB` por transferencia) con un máximo de 2 subidas y 2 descargas concurrentes en cupos separados, para que dos equipos que se envían archivos a la vez no se bloqueen. Toda espera tiene límite: 10 s por un cupo de subida (`Busy`), 30 s por la respuesta y 45 s sin recibir datos.
*   **Descubrimiento (`mdns-sd`):** anuncia `_localchat._udp.local.` con el identificador del dispositivo, versión de protocolo, puerto principal y, solo mientras el emparejamiento está activo, el puerto efímero de emparejamiento. Además se guarda la última dirección conocida de cada par en `trusted_peers`, desde el propio emparejamiento, como respaldo si el router filtra multicast; se alterna con la descubierta. Cada 5 s se comprueba la IP local: si cambia, se reinicia mDNS, se cierra la ventana de emparejamiento abierta (su dirección ya no sirve) y se vuelve a conectar sin reiniciar la app.
*   **Aislamiento total del emparejamiento:** el canal principal mantiene siempre un verificador TLS fijado exclusivamente a `trusted_peers` (sin aceptar certificados desconocidos bajo ninguna condición). Al activar el emparejamiento por 60 segundos se abre un **puerto UDP efímero separado** dedicado exclusivamente a `localchat-pair/2`, que se cierra al terminar, cancelar, expirar o alcanzar el límite de fallos.
*   **Emparejamiento simplificado (QR y manual):** en modo QR el anfitrión codifica su huella, token de un solo uso y dirección del puerto efímero, permitiendo *pinning* TLS inmediato. En modo manual el usuario solo ingresa dirección (o elige el anfitrión descubierto por mDNS) y un código corto de 8 caracteres. Ambos lados demuestran conocer el secreto (QR o código) con pruebas ligadas a la sesión TLS; el código manual se estira con 60 000 rondas de HMAC, y un compromiso previo del *nonce* impide que un intermediario busque una sesión con los mismos 6 dígitos. La defensa final contra intermediarios activos es la confirmación visual mutua de esos 6 dígitos. La interfaz recomienda el QR, cuyo token tiene 128 bits. `localchat-pair/2` no acepta la versión 1, para que nadie pueda forzar el modo antiguo: **la v0.1.0 no puede emparejarse con la v0.1.1**. Ninguno de los dos modos exige escribir huellas de 64 caracteres ni dependencias adicionales de PAKE.
*   **Verificación independiente del reloj:** dado que se toleran relojes desfasados, los verificadores TLS personalizados comprueban la huella SHA-256 exacta y la firma criptográfica del *handshake* TLS 1.3 sin rechazar certificados por caducidad de calendario (`notBefore`/`notAfter`).
*   **Revocación de dispositivos:** la acción "Revocar dispositivo" en la interfaz mueve el `device_id` a `revoked_peers`, cierra su sesión activa y bloquea tanto nuevas conexiones como el reenvío de mensajes *nuevos* originados por ese equipo (conservando su historial previo). Cuando un equipo se pierde o reemplaza, la revocación debe ejecutarse manualmente en ambos dispositivos restantes, y la interfaz lo explica. Revocar es reversible solo a propósito: un nuevo emparejamiento confirmado en ambas pantallas, con aviso de que el equipo estaba revocado, le devuelve la confianza; si un usuario reinstala la app desde cero se genera una nueva identidad y debe volver a emparejarse (restaurar una base antigua podría reutilizar secuencias).
*   **Almacenamiento de claves en reposo:** la clave privada Ed25519 se almacena en `redb` dentro del directorio privado de la aplicación, protegida por permisos del perfil de usuario (Windows) o sandbox de la app (Android). En Android se deshabilita `allowBackup` y se excluye la base en las reglas de extracción para evitar copias automáticas hacia la nube.

### Interfaces de Plataforma

*   **Interfaz (v0.2.0):** la barra superior tiene solo estado de los equipos, buscar y ajustes; los ajustes se abren junto al chat, que sirve de vista previa. Tres reglas se implementan igual en Rust y Kotlin y se prueban contra los mismos archivos de `testdata/`: los colores derivados de cada paleta (contraste mínimo 4,5:1), la búsqueda sin tildes y el Markdown básico. El Markdown solo cambia lo que se muestra, nunca lo que se guarda, envía o copia, y un enlace siempre deja ver su dirección real. La búsqueda recorre el historial con `list_messages`. Las miniaturas aceptan PNG, JPEG, WebP, GIF, BMP y HEIC reconocidos por su contenido, con límites de tamaño y memoria. Lo que otra app comparte en Android se acepta solo como `content://` ajeno, se envía directo (desde la v0.3.0) y se copia a `Descargas`, porque el permiso de lectura prestado termina al cerrar la app.
*   **Cliente de escritorio (`desktop-app`, `egui`/`eframe`):** hilo cronológico con enlaces clicables validados (`http`/`https`), envío de texto, arrastrar y soltar archivos (uno o varios; directorios rechazados con aviso), pegado de texto e imágenes del portapapeles (con límite de tamaño antes de codificar a PNG temporal), botón para abrir cada archivo recibido (directo solo para una lista de tipos seguros; el resto se muestra seleccionado en su carpeta), marca `Zone.Identifier` en lo recibido, una sola ventana por sesión de Windows, hora local, botón para abrir `Transferencia local`, botón "Reintentar descarga" para adjuntos no disponibles, panel de emparejamiento (QR + dirección/código manual + confirmación visual de 6 dígitos) y lista de pares con acción "Revocar dispositivo".
*   **Cliente Android (Jetpack Compose + UniFFI):** hilo cronológico con enlaces validados, envío de texto, selector `OpenDocument`, botón "Reintentar descarga", pantalla de emparejamiento (escáner QR CameraX + ZXing local con permiso `CAMERA` solicitado en tiempo de ejecución, vista QR propio, ingreso manual corto y confirmación de 6 dígitos), lista de pares con "Revocar dispositivo", ciclo de vida en primer plano atado a `ProcessLifecycleOwner` (con gracia de 20 s en `ON_STOP`), `WifiManager.MulticastLock` adquirido en primer plano y `FLAG_KEEP_SCREEN_ON` activo únicamente cuando hay transferencias en curso.

## Risks & Mitigations

| Riesgo | Impacto | Mitigación |
| :--- | :--- | :--- |
| **Path traversal, nombres reservados Windows o symlinks** | Escritura fuera de `Transferencia local` o `Descargas` | Re-saneamiento determinista local de `original_name`, creación no destructiva (`create_new`), verificación de padre canónico en Windows (compatible con OneDrive) y aislamiento vía `MediaStore.Downloads` en Android. |
| **Acceso no autorizado o DoS en Wi-Fi compartido** | Exposición de mensajes, bloqueo de emparejamiento o agotamiento de recursos | Canal principal fijado a `trusted_peers` en un puerto separado; emparejamiento en puerto efímero con TTL 60 s, 1 sesión concurrente, límite por IP y tope de 5 fallos post-handshake; límites `quinn` de handshakes y tramas. |
| **Consumo excesivo de RAM en archivos grandes** | Cierre forzado en celular/tablet | Buffers de 64 KiB, hash `BLAKE3` incremental, 2 subidas y 2 descargas como máximo y ventanas `quinn::TransportConfig` acotadas. |
| **Desfase de relojes entre equipos** | Saltos en sincronización delta o fallos TLS | Secuencias monótonas por origen para delta; verificador TLS que ignora `notBefore`/`notAfter` y valida huella + firma; reloj lógico híbrido opcional para orden visual UUIDv7. |
| **Aislamiento Wi-Fi (*AP Isolation*) o firewall Windows** | Los equipos no se descubren o no logran conectar | Dirección del emparejamiento y última conocida por par como respaldo a mDNS, con intento desde ambos lados; permiso del programa completo en el firewall documentado; estado claro de par inalcanzable sin recurrir a *relays*. |
| **Incompatibilidad de página de 16 KB en Android 15+** | Fallo al cargar librerías nativas `.so` en equipos nuevos | JNA `>= 5.18.1`, flags de enlazador `-Wl,-z,max-page-size=16384` y `useLegacyPackaging = false`. |
| **Expiración de permisos URI o copia en nube Android** | Fallo al servir archivos tras reinicio o fuga de clave privada | `takePersistableUriPermission` en `OpenDocument`, `android:allowBackup="false"` y exclusión explícita de `local_chat.redb` en `dataExtractionRules`. |
| **Corrupción de base `redb` o cambio de versión de protocolo** | Imposibilidad de abrir historial o sincronizar | Verificación explícita de `db_schema_version` y `PROTOCOL_VERSION`; ante corrupción se respalda el archivo dañado y se ofrece reiniciar identidad y re-emparejar; ante versión incompatible se muestra aviso legible. |

## Alternatives Considered

### Alternative A: `iroh` con relays públicos y descubrimiento pkarr

*   **Pros:** atraviesa NAT y funciona fuera de la red local usando claves públicas como dirección.
*   **Cons:** por defecto utiliza servidores *relay* y descubrimiento externo en internet; al deshabilitarlos para operar en LAN-only conserva el stack de *hole-punching* sin aportar ventajas frente a QUIC directo.
*   **Reason for Rejection:** la aplicación opera únicamente en red local sin tráfico hacia internet ni *relays*; `quinn` + `mdns-sd` + certificados TLS fijados evita incorporar clientes de relay, `pkarr` y *hole-punching*.

### Alternative B: Interfaz compartida en Tauri 2 para escritorio y Android

*   **Pros:** reutilización de vistas web (HTML/CSS/JS) entre Windows y Android.
*   **Cons:** requiere WebView/navegador embebido, toolchain Node.js y capas intermedias para `MediaStore.Downloads`, CameraX/ZXing y ciclo de vida en primer plano en Android Studio.
*   **Reason for Rejection:** se prioriza evitar un runtime WebView y trabajar directamente en Android Studio con Jetpack Compose + UniFFI en Android y una interfaz nativa en Rust (`egui`/`eframe`) en Windows.

### Alternative C: SQLite o almacenamiento de archivos binarios dentro de la base de datos

*   **Pros:** respaldo en un único archivo y herramientas externas ampliamente disponibles.
*   **Cons:** SQLite añade dependencia en C (`libsqlite3`) en la compilación cruzada a Android NDK; guardar binarios grandes dentro de la base duplica espacio frente al buzón del usuario e impide mover/borrar archivos desde el explorador.
*   **Reason for Rejection:** se utiliza `redb` (ACID, 100% Rust, sin dependencias C) exclusivamente para mensajes y metadatos, entregando archivos directamente en `Descargas` y `Transferencia local`.

### Alternative D: Android `Foreground Service` con notificación permanente

*   **Pros:** mantiene sincronización y descargas activas al salir de la app o apagar la pantalla.
*   **Cons:** exige un proceso residente y una notificación fija permanente en el sistema, con permisos adicionales en Android 13+/14+ y mantenimiento de conexión fuera del uso en primer plano.
*   **Reason for Rejection:** la sincronización móvil se limita al primer plano (con gracia de 20 s en `ProcessLifecycleOwner`), compensando cortes con `.part` reanudable en O(1) y `FLAG_KEEP_SCREEN_ON` durante transferencias activas. **Adoptada en la v0.3.0**, con interruptor en Ajustes.

### Alternative E: Caché oculto de archivos para el tercer dispositivo apagado

*   **Pros:** permite servir archivos aunque el usuario los haya movido o borrado del buzón en los otros equipos.
*   **Cons:** duplica permanentemente el espacio ocupado en disco y contradice el modelo de buzón único bajo control del usuario.
*   **Reason for Rejection:** no se mantienen cachés ocultos tras la entrega; si un archivo se mueve o borra antes de que el tercer equipo se conecte, el metadato queda en el historial como no disponible.

### Alternative F: Sincronización delta por marca de tiempo única (*last_seen_ts*)

*   **Pros:** estado mínimo (un solo entero `u64`).
*   **Cons:** cualquier desfase de reloj entre equipos provoca pérdida silenciosa de mensajes.
*   **Reason for Rejection:** un vector de versiones dinámico `(origin_device, origin_seq)` ocupa pocos bytes (24 bytes sin comprimir por dispositivo histórico) y garantiza convergencia del log de mensajes independiente del reloj del sistema.

### Alternative G: Solo mDNS sin caché de última dirección conocida

*   **Pros:** evita almacenar direcciones IP que pueden cambiar por DHCP.
*   **Cons:** algunos routers domésticos o redes mesh filtran multicast sin activar aislamiento total de clientes, impidiendo el descubrimiento.
*   **Reason for Rejection:** guardar `last_addr` por par en `trusted_peers` añade un intento de respaldo con bajo costo cuando mDNS no responde, manteniendo operación LAN-only.

## Non-Functional Requirements

### Seguridad, Límites y Privacidad (Constantes Nombradas)

*   `DB_SCHEMA_VERSION: u32 = 1`
*   `PROTOCOL_VERSION: u8 = 1`
*   `DEFAULT_SYNC_PORT: u16 = 41720`
*   `MAX_CONTROL_FRAME_BYTES: usize = 1_048_576` (1 MiB)
*   `MAX_DELTA_BATCH_COUNT: usize = 64` (además acotado por presupuesto de bytes `<= MAX_CONTROL_FRAME_BYTES - 1_024`)
*   `MAX_TEXT_MESSAGE_BYTES: usize = 65_536` (64 KiB UTF-8)
*   `MAX_CAPTION_BYTES: usize = 4_096` (4 KiB UTF-8)
*   `MAX_ORIGINAL_NAME_BYTES: usize = 255` (truncado antes de sanear si excede)
*   `MAX_FILENAME_BYTES: usize = 200` (aplica a `sanitized_name`, extensión `<= 32` bytes incluido `.`)
*   `MAX_DISPLAY_NAME_BYTES: usize = 64`
*   `MAX_MIME_TYPE_BYTES: usize = 128`
*   `MAX_CERT_DER_BYTES: usize = 4_096`
*   `MAX_VERSION_VECTOR_ENTRIES: usize = 32`
*   `MAX_FILE_SIZE_BYTES: u64 = 4_294_967_296` (4 GiB)
*   `CHUNK_SIZE_BYTES: usize = 65_536` (64 KiB)
*   `STAGING_DISK_MARGIN_BYTES: u64 = 16_777_216` (16 MiB)
*   `DISK_RESERVE_BYTES: u64 = 536_870_912` (512 MiB libres garantizados al recibir archivos)
*   `MAX_HLC_AHEAD_MS: u64` (10 años)
*   `STAGING_PART_TTL_SECS: u64 = 604_800` (7 días)
*   `MAX_CONCURRENT_BLOB_STREAMS: usize = 2` (por sentido: 2 subidas y 2 descargas)
*   `MAX_TRUSTED_PEERS: usize = 4` (aviso en UI al superar 2 pares remotos para facilitar reemplazo lado a lado antes de revocar el antiguo)
*   `MAX_RESUME_RESETS: u32 = 2`
*   `MAX_CLIPBOARD_IMAGE_PIXELS: u64 = 67_108_864` (64 MP)
*   `PAIRING_TTL_SECS: u64 = 60`
*   `PAIRING_CONFIRM_TIMEOUT_SECS: u64 = 30`
*   `MAX_PAIRING_ATTEMPTS: u32 = 5` (solo fallos de formato/HMAC post-handshake)
*   `PAIRING_IP_FAIL_LIMIT: u32 = 2` (enfriamiento de 10 s por IP)
*   **Requisito de red en tiempo de ejecución:** el binario no debe incluir clientes HTTP, endpoints de telemetría ni resolución DNS unicast/STUN/TURN externa. El tráfico de red se restringe a UDP LAN (`quinn`) y multicast LAN (`mdns-sd`).
*   **Material en memoria:** el token efímero de emparejamiento se almacena en `Zeroizing<[u8; 16]>`. (En Kotlin/Java, las cadenas `String` son inmutables y no pueden limpiarse de forma garantizada en memoria; la protección en reposo de `identity_key_pkcs8` depende de los permisos privados del perfil/sandbox del SO).
*   **Criterio de severidad para revisión de seguridad:**
    *   *Crítico:* ejecución remota, escape de ruta fuera de `Transferencia local` / `Descargas`, aceptación de tráfico no autenticado en el canal principal o fuga de clave privada hacia servicios externos.
    *   *Alto:* omisión de autenticación/confirmación en `localchat-pair/2`, agotamiento de memoria/disco sin límite desde la LAN, falsificación o inyección de esquema al abrir enlaces, o vulnerabilidad CVSS `>= 7.0` aplicable en dependencias.

### Rendimiento, Diagnóstico y Compatibilidad

*   **Ventanas QUIC acotadas (`quinn::TransportConfig`):** `stream_receive_window = 1_572_864` (1.5 MiB), `receive_window = 3_670_016` (3.5 MiB), `send_window = 1_572_864` (1.5 MiB), `keep_alive_interval = 15 s`, `max_idle_timeout = 45 s`, `max_concurrent_bidi_streams = 8`, `max_concurrent_uni_streams = 0`.
*   **Hilos:** todo I/O de archivos y hashing `BLAKE3` corre fuera de los hilos de UI y fuera del bucle async (`tokio::task::spawn_blocking`).
*   **Diagnóstico local:** logs rotativos locales acotados a `5 MiB` (1 archivo anterior) redactando cuerpo de mensajes, tokens de emparejamiento y claves privadas.
*   **Objetivos de aceptación:** convergencia de texto en LAN `< 500 ms` (p95); uso de buffers de aplicación por transferencia `<= 2 MiB`; reconexión y arranque de reanudación `.part` `< 1 s` sin releer el prefijo completo.
*   **Plataformas soportadas:** Windows 10/11 (`x86_64`) y Android 10+ (`minSdk = 29`, `compileSdk = 36`, `targetSdk = 36`; ABIs `arm64-v8a`, `armeabi-v7a` y `x86_64`).

--------------------------------------------------------------------------------

## Detailed Implementation Plan

### Workspace y Dependencias

Workspace Cargo (`resolver = "2"`, `edition = "2021"`) con cuatro crates: `crates/core-storage`, `crates/core-sync`, `crates/core-ffi` (`[lib] name = "core_ffi"`, `crate-type = ["cdylib", "rlib"]`) y `crates/desktop-app`.

Dependencias exactas del workspace (`[workspace.dependencies]`):

*   **Almacenamiento e integridad:**
    *   `redb = "2"`
    *   `postcard = { version = "1", features = ["alloc"] }`
    *   `serde = { version = "1", features = ["derive"] }`
    *   `uuid = { version = "1", features = ["v7"] }` (sin feature `serde` innecesaria)
    *   `blake3 = "1"`
    *   `mime_guess = "2"` (respaldo cuando `mime_type` es `None` en `send_attachment`)
    *   `dunce = "1"` (limpieza de prefijo `\\?\` en Windows para `open::that`)
*   **Red, URLs y criptografía:**
    *   `tokio = { version = "1", features = ["rt-multi-thread", "macros", "sync", "time", "io-util", "fs", "net"] }`
    *   `quinn = { version = "0.11", default-features = false, features = ["runtime-tokio", "rustls-ring"] }`
    *   `rustls = { version = "0.23", default-features = false, features = ["ring", "std"] }`
    *   `rustls-pki-types = "1"`
    *   `rcgen = { version = "0.13", default-features = false, features = ["crypto", "ring"] }`
    *   `mdns-sd = "0.11"` (verificar contra `cargo audit` y probar en dispositivo Android físico puerto UDP 5353)
    *   `hmac = "0.12"`, `sha2 = "0.10"`, `subtle = "2"`, `rand = "0.8"`
    *   `zeroize = { version = "1", features = ["derive"] }`
    *   `base64 = "0.22"`, `data-encoding = "2"`, `hex = "0.4"`, `url = "2"`
*   **Soporte:**
    *   `thiserror = "2"`, `tracing = "0.1"`, `tracing-subscriber = { version = "0.3", features = ["env-filter"] }`
*   **FFI Android (`crates/core-ffi`):**
    *   `uniffi = "0.28"` (sin feature `cli` en la librería `cdylib`)
    *   Feature opcional `bindgen = ["uniffi/cli"]` para el binario `[[bin]] name = "uniffi-bindgen" path = "src/uniffi_bindgen.rs" required-features = ["bindgen"]`
*   **Escritorio (`crates/desktop-app`):**
    *   `eframe = "0.31"`, `egui = "0.31"`, `arboard = "3"`, `image = { version = "0.25", default-features = false, features = ["png"] }`, `qrcode = "0.14"`, `open = "5"`, `dirs = "6"`, `rfd = "0.15"`, `tokio` (workspace)
*   **Android (Gradle / Kotlin — versiones fijas):**
    *   Gradle wrapper `8.11.1`, AGP `8.7.3` (`>= 8.5.1` para alineación 16 KB), Kotlin `2.0.21` (con plugin `org.jetbrains.kotlin.plugin.compose`)
    *   `namespace = "com.transferencialocal"`, `applicationId = "com.transferencialocal"`, `minSdk = 29`, `compileSdk = 36`, `targetSdk = 36`, `jvmTarget = "17"`
    *   `androidx.compose:compose-bom:2024.12.01` (`ui`, `material3`, `ui-tooling-preview`)
    *   `androidx.activity:activity-compose:1.9.3`
    *   `androidx.lifecycle:lifecycle-process:2.8.7`
    *   `androidx.lifecycle:lifecycle-viewmodel-compose:2.8.7`
    *   `androidx.camera:camera-core:1.4.1`, `camera-camera2:1.4.1`, `camera-lifecycle:1.4.1`, `camera-view:1.4.1`
    *   `com.google.zxing:core:3.5.3`
    *   `net.java.dev.jna:jna:5.18.1@aar` (alineación ELF 16 KB)
    *   `org.jetbrains.kotlinx:kotlinx-coroutines-android:1.9.0` (solo para `Dispatchers.IO` en `ChatViewModel`)

### Rutas de Almacenamiento Local

*   **Windows:**
    *   Base de datos: `%LOCALAPPDATA%\TransferenciaLocal\local_chat.redb`
    *   Staging `.part`: `%LOCALAPPDATA%\TransferenciaLocal\staging\<blake3_lower_hex>.part`
    *   Logs: `%LOCALAPPDATA%\TransferenciaLocal\logs\local_chat.log`
    *   Acceso remoto: `relay_token` (dirección del relevo y token de este PC) y `mcp_audit.jsonl` (registro de llamadas), en la misma carpeta y solo legibles por el usuario
    *   Token del puente local: `%LOCALAPPDATA%\TransferenciaLocal\bridge_token` (se crea al activarlo por primera vez)
    *   Buzón recibido: `dirs::document_dir().join("Transferencia local")` (respaldo si `document_dir()` devuelve `None`: `%USERPROFILE%\Transferencia local` con advertencia en UI)
*   **Android:**
    *   Base de datos: `<context.filesDir>/local_chat.redb`
    *   Staging `.part`: `<context.filesDir>/staging/<blake3_lower_hex>.part` (no `cacheDir`)
    *   Logs: `<context.filesDir>/logs/local_chat.log`
    *   Buzón recibido: `MediaStore.Downloads` (`RELATIVE_PATH = Environment.DIRECTORY_DOWNLOADS`)

### Esquema de Base de Datos (`core-storage`, `redb`)

`core-storage` es estrictamente síncrono (`std::fs`, sin dependencia de `tokio`). Todos los registros `postcard` se decodifican con `postcard::take_from_bytes` verificando `remainder.is_empty()`. Si `meta["db_schema_version"]` existe y difiere de `DB_SCHEMA_VERSION`, `Storage::open` retorna `StorageError::SchemaMismatch { found, expected }`.

| Tabla `redb` | Clave | Valor | Propósito |
| :--- | :--- | :--- | :--- |
| `meta` | `&str` | `&[u8]` | `"db_schema_version"` (`1u32` LE), `"device_id"` (`DeviceId` 16 B, UUIDv4 aleatorio), `"display_name"` (UTF-8 saneado), `"identity_key_pkcs8"` (DER Ed25519), `"identity_cert_der"` (DER X.509), `"last_hlc_ms"` (`u64` LE). |
| `trusted_peers` | `DeviceId` (`[u8; 16]`) | `postcard(TrustedPeer)` | Certificados TLS fijados y última dirección conocida. |
| `revoked_peers` | `DeviceId` (`[u8; 16]`) | `u64` (`revoked_at_ms`) | Dispositivos revocados localmente (impide conexión y reenvío de mensajes nuevos). |
| `messages` | `[u8; 16]` (UUIDv7 BE) | `postcard(MessageRecord)` | Log *append-only* ordenado cronológicamente por byte-order. |
| `origin_index` | `(DeviceId, u64)` | `[u8; 16]` (`msg_id`) | Índice para consultas delta por rango `origin_seq`. |
| `version_vector` | `DeviceId` | `u64` (`max_contiguous_seq`) | Prefijo contiguo más alto conocido por cada origen (incluye orígenes históricos/revocados). |
| `blobs` | `[u8; 32]` (`blake3`) | `postcard(LocalBlobEntry)` | Deduplicación y estado local del archivo. |

```text
type DeviceId = [u8; 16]; // Formato texto: 32 hex minúsculas sin guiones (device_id_hex)
                          // Formato msg_id en FFI: UUIDv7 con guiones minúsculas (RFC 9562)
                          // Formato hashes/huellas en FFI: hex minúsculas sin separadores

TrustedPeer {
  device_id: DeviceId,
  display_name: String,       // saneado <= 64 bytes UTF-8
  cert_sha256: [u8; 32],
  cert_der: Vec<u8>,          // <= 4_096 bytes
  last_addr: Option<String>,  // "ip:port" respaldo mDNS
  paired_at_ms: u64,          // Unix epoch ms (pre-epoch clamped a 0)
}

MessageRecord {
  msg_id: [u8; 16],           // UUIDv7 (HLC: max(wall_ms, last_hlc_ms))
  origin_device: DeviceId,
  origin_seq: u64,            // >= 1, monótona contigua por origin_device
  created_at_ms: u64,         // reloj real del emisor
  body: MessageBody,
}

MessageBody =
  | Text { content: String }  // 1..=65_536 bytes UTF-8 (trim empty rechazado)
  | Attachment(AttachmentMeta)

AttachmentMeta {
  original_name: String,      // <= 255 bytes UTF-8 sin chars de control
  sanitized_name: String,     // referencia; el receptor SIEMPRE re-sanea original_name
  size_bytes: u64,            // 0..=4_294_967_296
  mime_type: String,          // <= 128 bytes, RFC 6838 o application/octet-stream
  blake3: [u8; 32],
  caption: Option<String>,    // 1..=4_096 bytes UTF-8 (cadena vacía -> None)
}

LocalBlobEntry {
  blake3: [u8; 32],
  size_bytes: u64,
  local_locator: String,      // ruta absoluta (Windows) | content:// URI (Android) | "" si no disponible
  state: BlobState,
  updated_at_ms: u64,
}

BlobState =
  | Available
  | Partial { staging_file: String, received_bytes: u64 } // nombre relativo "<blake3>.part"
  | UnavailableAtSource
  | SourceChanged             // el archivo original cambió después de enviarse
```

### API Pública de `core-storage`

*   `StorageError`: `Redb(redb::Error)`, `Codec(String)`, `Io(std::io::Error)`, `SchemaMismatch { found: u32, expected: u32 }`, `PathEscape`, `InvalidInput(String)`, `LimitExceeded(&'static str)`, `SequenceConflict { origin: DeviceId, seq: u64 }`, `TrustedPeersFull`, `NotFound`.
*   `Storage`:
    *   `open(db_path: &Path) -> Result<Self, StorageError>`
    *   `get_or_init_identity(&self, default_display_name: &str) -> Result<LocalIdentity, StorageError>`
    *   `insert_local_message(&self, body: MessageBody) -> Result<MessageRecord, StorageError>`
    *   `insert_remote_message(&self, record: &MessageRecord) -> Result<InsertOutcome, StorageError>` (`Inserted` | `Duplicate` | `GapDetected { expected_seq: u64 }` | `OriginRevoked`)
    *   `list_messages(&self, before_msg_id: Option<[u8; 16]>, limit: usize) -> Result<Vec<MessageRecord>, StorageError>` (`before_msg_id` exclusivo, resultado cronológico ascendente, `limit` acotado a `1..=200`; si `before_msg_id` no existe retorna lista vacía)
    *   `list_messages_after(&self, after_msg_id: Option<[u8; 16]>, limit: usize) -> Result<Vec<MessageRecord>, StorageError>` (hacia adelante, sin los borrados; un cursor desconocido es `NotFound`)
    *   `list_messages_by_origin_after(&self, origin: &DeviceId, after_origin_seq: u64, limit: usize) -> Result<Vec<MessageRecord>, StorageError>` (por secuencia de origen, sin huecos; incluye los borrados)
    *   `delta_after(&self, remote_vv: &BTreeMap<DeviceId, u64>, max_bytes: usize, max_count: usize) -> Result<(Vec<MessageRecord>, bool), StorageError>` (usa `checked_add(1)` ante `u64::MAX`, orden ascendente por `origin_seq`)
    *   `version_vector(&self) -> Result<BTreeMap<DeviceId, u64>, StorageError>`
    *   `trusted_peers(&self) -> Result<Vec<TrustedPeer>, StorageError>` / `upsert_trusted_peer(&self, peer: &TrustedPeer) -> Result<(), StorageError>` (permite actualizar un `device_id` existente cuando `len == MAX_TRUSTED_PEERS`, error `TrustedPeersFull` para un nuevo par sobre el límite) / `update_peer_last_addr(&self, id: DeviceId, addr: &str) -> Result<(), StorageError>`
    *   `trust_paired_peer(&self, peer: &TrustedPeer) -> Result<bool, StorageError>` (alta tras un emparejamiento confirmado; levanta una revocación previa en la misma transacción) / `revoke_peer(&self, id: DeviceId) -> Result<(), StorageError>` (mueve de `trusted_peers` a `revoked_peers` conservando `messages` y `version_vector`) / `is_revoked(&self, id: DeviceId) -> Result<bool, StorageError>`
    *   `get_blob(&self, blake3: &[u8; 32]) -> Result<Option<LocalBlobEntry>, StorageError>` / `upsert_blob(&self, entry: &LocalBlobEntry) -> Result<(), StorageError>` / `list_partial_blobs(&self) -> Result<Vec<LocalBlobEntry>, StorageError>`

### Reglas Deterministas de Saneamiento (`sanitizer.rs`)

1.  **`sanitize_filename(raw: &str, blake3: &[u8; 32]) -> String`:**
    *   Truncar entrada a `MAX_ORIGINAL_NAME_BYTES` (255 bytes) en frontera UTF-8.
    *   Dividir por `/` y `\`, conservar solo el último segmento no vacío.
    *   Eliminar `\0`, control ASCII (`0x00..=0x1F`, `0x7F`), controles bidireccionales Unicode (`U+202A..=U+202E`, `U+2066..=U+2069`) y `< > : " / \ | ? *`.
    *   Recortar espacios y puntos al inicio y al final (por diseño `.env` pasa a `env`).
    *   Extraer *extensión* dividiendo en el **último** `.` (conservando la extensión incluyendo el `.` si mide `<= 32` bytes; si excede, se integra al *stem*).
    *   Si el *stem* previo al primer `.` (en mayúsculas) coincide con `CON`, `PRN`, `AUX`, `NUL`, `CONIN$`, `CONOUT$`, `COM1..COM9` o `LPT1..LPT9`, anteponer `_`.
    *   Si el resultado queda vacío o es `.` / `..`, devolver `archivo_<8_lower_hex_blake3>`.
    *   Truncar *stem* en frontera UTF-8 para que `stem.len() + ext.len() <= 200` sin dejar punto colgante ni *stem* vacío.
2.  **`sanitize_display_name(raw: &str) -> String`:** eliminar caracteres de control y bidireccionales Unicode, `trim()`, truncar UTF-8 a `64` bytes; si queda vacío, devolver `"Dispositivo"`.
3.  **`sanitize_mime_type(raw: Option<&str>, filename: &str) -> String`:** si es `None`, usar `mime_guess::from_path(filename).first_raw()`. Validar contra gramática RFC 6838 simplificada `^[a-z0-9][a-z0-9!#$&^_.+-]{0,62}/[a-z0-9][a-z0-9!#$&^_.+-]{0,62}$` (en minúsculas, `<= 128` bytes); si falla, normalizar a `"application/octet-stream"`.
4.  **Colisiones y contención en Windows (`DesktopBlobSink`):**
    *   Resolver `inbox_dir = dirs::document_dir().map(|d| d.join("Transferencia local"))` (respaldo `%USERPROFILE%\Transferencia local`), ejecutar `create_dir_all` y canonicalizar la raíz una sola vez (`root = canonicalize(inbox_dir)`). Esto soporta redirecciones OneDrive/KFM sin falsos positivos.
    *   Para mostrar o abrir con `open::that`, usar `dunce::canonicalize` para quitar el prefijo `\\?\`.
    *   Probar creación no destructiva (`OpenOptions::create_new(true)`): `stem.ext`, luego `stem (1).ext .. stem (100).ext`, y finalmente `stem_<8_lower_hex_blake3>.ext` (re-truncando `stem` para mantener `<= 200` bytes UTF-8).
    *   Verificar que `canonicalize(target_parent) == root` y que el archivo destino no sea un enlace simbólico (`symlink_metadata`).
    *   En `rename` entre volúmenes (`ERROR_NOT_SAME_DEVICE = 17`), copiar a `.tmp_<8_hex>` dentro de `inbox_dir`, recalcular `BLAKE3`, ejecutar `sync_all()`, renombrar sin sobrescribir y borrar el `.part` (reintentar hasta 3 veces ante `ERROR_SHARING_VIOLATION = 32` de OneDrive).

### Contrato de Protocolo en Red y TLS (`core-sync`)

*   **Framing de control y emparejamiento:** `[len: u32 BE][proto_version: u8 = 0x01][payload: postcard]` donde `len = 1 + payload.len()` y `1 <= len <= 1_048_576`. Todo frame con `len == 0`, `len > MAX_CONTROL_FRAME_BYTES`, `proto_version != 0x01` o bytes sobrantes cierra el stream con código de aplicación QUIC:
    *   `ERR_INVALID_FRAME = 1`, `ERR_UNSUPPORTED_VERSION = 2`, `ERR_LIMIT_EXCEEDED = 3`, `ERR_PAIRING_CLOSED = 4`, `ERR_PAIRING_BUSY = 5`, `ERR_PAIRING_AUTH_FAILED = 6`, `ERR_REVOKED = 7`.
*   **Configuración TLS (`rustls 0.23` + `quinn 0.11`):**
    *   Usar `ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))` y `QuicServerConfig::try_from` / `QuicClientConfig::try_from`.
    *   SNI fijo `"localchat.internal"` en `Endpoint::connect`.
    *   Certificados autofirmados creados con `rcgen` (`PKCS_ED25519`). Todos los verificadores personalizados validan firma TLS 1.3 y comparan huellas SHA-256 con `subtle::ConstantTimeEq`, **omitiendo** validación de `notBefore`/`notAfter` para tolerar relojes desfasados.
    *   **Endpoint principal (puerto UDP `41720` o `0`):** `alpn_protocols = [b"localchat/3", b"localchat/2", b"localchat/1"]` (cada mensaje solo se envía si se negoció la versión que lo agregó), `with_client_auth_cert` obligatorio en cliente. Ambos verificadores aceptan exclusivamente huellas presentes en `trusted_peers` y ausentes de `revoked_peers`. Desempate de conexión simultánea: el equipo con `device_id` lexicográficamente menor inicia la conexión saliente, y el mayor lo intenta también si tras 2 ciclos sigue sin conexión; si ocurren colisiones, se conserva la sesión abierta por el `device_id` menor. Antes de rechazar un duplicado, o si un par conectado se anuncia en otra dirección, se comprueba que la sesión existente siga viva: se envía un `DeltaRequest` y, si en 3 s no llega nada, se cierra y se usa la nueva. Así, un equipo que desapareció sin que llegara su aviso de cierre no queda bloqueado hasta `max_idle_timeout`.
    *   **Endpoint de emparejamiento (`localchat-pair/2`, puerto UDP efímero `0`):** se instancia solo al activar el modo de emparejamiento (60 s) y se cierra al finalizar. `alpn_protocols = [b"localchat-pair/2"]`, `with_client_auth_cert` obligatorio en cliente. El servidor acepta cualquier certificado Ed25519 válido durante el *handshake* para obtener `peer_fp` de `connection.peer_identity()`.
*   **Descubrimiento `mdns-sd`:** servicio `_localchat._udp.local.`, instancia `lc-<primeros_12_hex_device_id>`, TXT: `id=<device_id_hex>`, `v=1`, `port=<sync_port>`, y opcional `pair_port=<ephemeral_port>` mientras emparejamiento está abierto. Filtrar self-discovery por `device_id`. Al crear QR, seleccionar IP IPv4 privada RFC1918 (priorizando interfaz Wi-Fi/Ethernet sobre adaptadores virtuales WSL/Hyper-V/VPN; UI permite elegir si hay varias).
*   **Enums de red (`postcard`, orden fijo de variantes):**

```text
// Stream bidireccional de control en localchat/3 (abierto por el cliente)
enum ControlMessage {
  Hello { device_id: DeviceId, display_name: String, version_vector: Vec<(DeviceId, u64)> }, // máx 32 entradas
  DeltaBatch { messages: Vec<MessageRecord>, has_more: bool }, // <= 64 msgs Y <= MAX_CONTROL_FRAME_BYTES - 1_024
  DeltaRequest { from_vector: Vec<(DeviceId, u64)> },          // disparado si NewMessage detecta gap
  NewMessage(MessageRecord),
  BlobAvailable { blake3: [u8; 32] },                          // v2: terminé de recibir este archivo
  DeletionDigest { digest: [u8; 32] },                         // v3: justo después de Hello
  Deletions { orders: Vec<DeletionOrder>, results: Vec<DeletionResult> }, // v3: <= 1_024 de cada uno
  OriginalsRequest { msg_ids: Vec<[u8; 16]> },                 // v3: <= 1_024; se responde con DeltaBatch
}
// Al conectar, ambos lados intercambian Hello y envían lotes DeltaBatch de forma bidireccional
// en orden ascendente de origin_seq. Mientras el delta inicial está en curso, los NewMessage con
// origin_seq > current + 1 se responden con DeltaRequest en lugar de avanzar version_vector.

// Stream bidireccional de blob en localchat/2 (MAX_CONCURRENT_BLOB_STREAMS = 2 por sentido)
struct BlobRequest {
  blake3: [u8; 32],
  offset: u64,
  tail_blake3: Option<[u8; 32]>, // obligatorio si offset > 0; hash de [offset.saturating_sub(65_536)..offset]
}
enum BlobResponse { // enviado con framing estándar; si es Ok, siguen raw bytes contiguos (total_size - start_offset)
  Ok { total_size: u64, start_offset: u64 },
  Unavailable,      // no lo tengo (a un par v1 también se le responde esto en los casos nuevos)
  InvalidOffset,    // offset > total_size
  PrefixMismatch,   // tail_blake3 o total_size no coinciden -> receptor resetea .part a 0 (máx 2 resets)
  SizeExceeded,     // > MAX_FILE_SIZE_BYTES
  NotYet,           // v2: lo estoy descargando; avisaré con BlobAvailable
  Busy,             // v2: sin cupo de subida ahora
  Changed,          // v2: el archivo original cambió
}

// Stream bidireccional en localchat-pair/2 (máx 1 sesión activa concurrente)
enum PairingMode { Qr = 0, Manual = 1 }
enum PairingMessage {
  PairInit { mode: PairingMode, peer_device_id: DeviceId, display_name: String, sync_port: u16, nonce_commitment: [u8; 32] },
  PairChallenge { host_device_id: DeviceId, host_display_name: String, host_sync_port: u16, host_nonce: [u8; 32] },
  PairReveal { peer_nonce: [u8; 32], proof: [u8; 32] },  // abre el compromiso y prueba el secreto
  PairAccept { proof: [u8; 32] },                        // el anfitrión prueba el mismo secreto
  PairCommit { accepted: bool },
}
```

*   **Fórmulas criptográficas de emparejamiento (`pairing.rs`):**
    *   `tok`: 16 bytes aleatorios (`Zeroizing<[u8; 16]>`).
    *   `uri_qr`: `localchat-pair://v1?fp=<64_lower_hex>&tok=<22_char_base64url_nopad>&addr=<ip:pair_port>`.
    *   `manual_code`: primeros 8 caracteres de `RFC4648_BASE32_UPPER_NOPAD(SHA-256("manual-v1" || tok))`.
    *   `ekm_32`: `connection.export_keying_material(b"EXPERIMENTAL-localchat-pair-v2", b"", &mut buf)` (32 bytes).
    *   `nonce_commitment = SHA-256("pair-commit-v2" || ekm_32 || peer_nonce_32)`: el equipo que se une fija su *nonce* antes de ver el del anfitrión, por lo que ninguno puede elegir el resultado del SAS.
    *   Clave de prueba: `K0 = HMAC-SHA256(secreto, dominio || ekm_32)`, con `secreto = tok`, `dominio = "pair-qr-v2"` en QR, y `secreto = manual_code_upper_ascii`, `dominio = "pair-manual-v2"` en modo manual. En modo manual se itera `Ki = HMAC-SHA256(secreto, Ki-1)` 60 000 veces.
    *   `transcript`: SHA-256 de modo, `ekm_32`, huellas, `device_id`, puertos de sincronización y *nonces* de ambos equipos.
    *   Pruebas: `HMAC-SHA256(K, "proof-peer-v2" || transcript)` en `PairReveal` y `HMAC-SHA256(K, "proof-host-v2" || transcript)` en `PairAccept`, verificadas con `hmac::Mac::verify_slice`.
    *   SAS de 6 dígitos (mostrado en ambos equipos solo si ambas pruebas son válidas): `SHA-256("sas-v2" || transcript)`, primeros 4 bytes BE módulo 1 000 000, con formato `XXX-XXX`.
    *   Orden de cierre: ambos envían `PairCommit { accepted }` dentro de `PAIRING_CONFIRM_TIMEOUT_SECS = 30`. Solo si ambos aceptan se inserta en `trusted_peers` y se cierra el puerto efímero.
    *   Control de abuso: máximo 1 sesión activa (`ERR_PAIRING_BUSY`); `2` fallos/IP -> enfriamiento 10 s; `MAX_PAIRING_ATTEMPTS = 5` se incrementa únicamente por mensajes malformados o pruebas inválidas (no por desconexiones TLS pre-`PairInit` ni por rechazo del usuario).
*   **Trait unificado `BlobSink` (definido en `core-sync`):**
    *   `publish_verified_blob(&self, staging_path: &Path, sanitized_name: &str, mime_type: &str, blake3: &[u8; 32]) -> Result<String, SinkError>`
    *   `blob_exists_with_size(&self, local_locator: &str, expected_size: u64) -> bool`
    *   `open_blob_reader(&self, local_locator: &str) -> Result<Box<dyn BlobReader>, SinkError>` (`BlobReader`: `read_at(&mut self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize>` + `len(&self) -> u64`)
    *   `resolve_source_meta(&self, source_locator: &str) -> Result<u64, SinkError>` (devuelve `size_bytes`)
    *   `destination_dir(&self) -> Option<PathBuf>` (carpeta final, para comprobar también su espacio libre)
    *   `remove_file(&self, local_locator: &str, chosen_here: bool) -> DeletionOutcome` (sin `chosen_here`, solo archivos de la carpeta de recibidos y sin preguntar nada)
    *   Nota: el progreso `on_blob_progress` se emite con *throttling* (máx. cada `100 ms` o `1 MiB`, más un evento final al 100%).

### API Pública de `core-sync` y Contrato UniFFI (`crates/core-ffi`)

`core-ffi` expone métodos síncronos (usando un runtime `tokio` interno en `LocalChatNode`) con `uniffi::setup_scaffolding!()`. Android invoca métodos con I/O en `Dispatchers.IO`. Las interfaces callback usan `Arc<dyn ...>` con `: Send + Sync` (`#[uniffi::export(with_foreign)]`).

```text
record NodeConfig {
  data_dir: String,           // directorio donde vive local_chat.redb
  staging_dir: String,        // filesDir/staging (Android) | %LOCALAPPDATA%\TransferenciaLocal\staging (Windows)
  display_name: String,
  sync_port: u16?,            // None -> DEFAULT_SYNC_PORT (41720) con fallback a 0
  advertise_ip: String?,      // None -> autoselección de IPv4 privada RFC1918
}

record LocalInfoDto { device_id_hex: String, display_name: String, sync_port: u16, local_ips: Vec<String> }
record PeerDto { device_id_hex: String, display_name: String, cert_fp_hex: String, online: bool, last_addr: String? }
record PairingPayloadDto { session_id: String, qr_uri: String, addr: String, manual_code: String, expires_at_ms: u64 }

enum BlobStateDto { Available, Partial { received_bytes: u64, total_bytes: u64 }, Pending, UnavailableAtSource, SourceChanged }
enum MessageKindDto { Text, Attachment }
record MessageDto {
  msg_id: String,             // UUIDv7 con guiones minúsculas
  origin_device_hex: String,
  is_local: bool,
  created_at_ms: u64,
  kind: MessageKindDto,
  text: String?,              // texto o caption
  original_name: String?,
  sanitized_name: String?,
  size_bytes: u64?,
  mime_type: String?,
  blake3_hex: String?,
  local_locator: String?,
  blob_state: BlobStateDto?,
}

enum FfiError { InvalidInput(String), Storage(String), Network(String), Pairing(String), LimitExceeded(String) }
enum SinkError { Io(String), PermissionDenied(String), NotFound(String), DiskFull(String) }

callback interface PlatformBlobSink: Send + Sync {
  publish_verified_blob(staging_path: String, sanitized_name: String, mime_type: String, blake3_hex: String) -> Result<String, SinkError>;
  blob_exists_with_size(local_locator: String, expected_size: u64) -> bool;
  open_read_fd(local_locator: String) -> Result<i32?, SinkError>;        // Android detachFd(); None si no es seekable
  read_chunk(local_locator: String, offset: u64, len: u32) -> Result<Vec<u8>, SinkError>; // fallback <= 64 KiB
  resolve_source_size(source_locator: String) -> Result<u64, SinkError>;
}

callback interface UiEventListener: Send + Sync {
  on_message_added(msg: MessageDto);
  on_blob_progress(blake3_hex: String, received_bytes: u64, total_bytes: u64);
  on_blob_state_changed(blake3_hex: String, state: BlobStateDto, local_locator: String?);
  on_blob_download_failed(blake3_hex: String, message: String);           // texto listo para mostrar
  on_peer_status_changed(device_id_hex: String, online: bool);
  on_pairing_confirmation_needed(session_id: String, peer_name: String, sas_code: String, previously_revoked: bool);
  on_pairing_finished(session_id: String, success: bool, reason: String?, window_closed: bool);
  on_active_transfer_count_changed(count: u32);
  on_warning(message: String);
}

object LocalChatNode {
  constructor(config: NodeConfig, blob_sink: Arc<PlatformBlobSink>, listener: Arc<UiEventListener>) -> Result<Self, FfiError>;
  fn local_info(&self) -> LocalInfoDto;
  fn start(&self) -> Result<(), FfiError>;  // idempotente y repetible; abre UDP + mDNS
  fn stop(&self);                           // libera UDP + mDNS, aborta transferencias guardando .part, mantiene redb abierto
  fn send_text(&self, text: String) -> Result<MessageDto, FfiError>;
  fn send_attachment(&self, source_locator: String, original_name: String, mime_type: String?, caption: String?) -> Result<MessageDto, FfiError>;
  fn list_messages(&self, before_msg_id: String?, limit: u32) -> Result<Vec<MessageDto>, FfiError>;
  fn list_peers(&self) -> Result<Vec<PeerDto>, FfiError>;
  fn start_pairing(&self) -> Result<PairingPayloadDto, FfiError>;
  fn cancel_pairing(&self);                 // cancela ventana de host y/o intento saliente activo
  fn confirm_pairing(&self, session_id: String, accept: bool) -> Result<(), FfiError>;
  fn pair_with_qr(&self, qr_uri: String) -> Result<String, FfiError>; // retorna session_id
  fn pair_with_manual(&self, addr: String, manual_code: String) -> Result<String, FfiError>;
  fn list_pairing_hosts(&self) -> Vec<DiscoveredPairingHostDto>; // descubierto vía mDNS pair_port
  fn revoke_peer(&self, device_id_hex: String) -> Result<(), FfiError>;
  fn retry_blob_download(&self, blake3_hex: String) -> Result<(), FfiError>; // limpia caché negativo y consulta pares en línea
}
```

*(En `core-sync`, `LocalChatEngine` expone los mismos métodos nativos con tipos Rust y un canal `tokio::sync::broadcast::Sender<EngineEvent>` que `desktop-app` consume directamente sin pasar por `core-ffi`.)*

### Matriz de Propiedad y Archivos Objetivo

Cada archivo tiene un único responsable de escritura.

#### Fase 0 — Coordinador (scaffold compilable)
1.  `Cargo.toml` (Create): workspace, `resolver = "2"`, `[workspace.dependencies]`, miembros (`core-storage`, `core-sync`, `core-ffi`, `desktop-app`).
2.  `Cargo.lock` (Create): generado al verificar resolución de dependencias.
3.  `.cargo/config.toml` (Create): linker flags `-C link-arg=-Wl,-z,max-page-size=16384` y `-C link-arg=-Wl,-z,common-page-size=16384` para `aarch64-linux-android` y `x86_64-linux-android`.
4.  `.gitignore` (Create): `target/`, `android/.gradle/`, `android/.idea/`, `android/build/`, `android/app/build/`, `android/app/src/main/jniLibs/`, `android/app/src/main/java/uniffi/`, `local.properties`, `*.jks`, `*.keystore`, `*.redb*`, `*.part`.
5.  `README.md` (Create): secciones de compilación escritorio, Android Studio, permiso del programa en el firewall y comandos de auditoría de seguridad.
6.  Stubs mínimos de Fase 0 para que Fase 1A compile sin errores de miembros faltantes: `crates/core-ffi/Cargo.toml`, `crates/core-ffi/src/lib.rs`, `crates/desktop-app/Cargo.toml`, `crates/desktop-app/src/main.rs` (reemplazados por sus workers en Fase 1B).

#### Worker `@core-storage`
7.  `crates/core-storage/Cargo.toml` (Create)
8.  `crates/core-storage/src/error.rs` (Create): `StorageError`.
9.  `crates/core-storage/src/types.rs` (Create): tipos, constantes nombradas (`DB_SCHEMA_VERSION`, `MAX_*`).
10. `crates/core-storage/src/sanitizer.rs` (Create): `sanitize_filename`, `sanitize_display_name`, `sanitize_mime_type`, helpers de contención/colisión Windows (`dunce`, `create_new`, `<= 100` intentos).
11. `crates/core-storage/src/blob.rs` (Create): hashing `BLAKE3` incremental (64 KiB), verificación de ventana final de 64 KiB, limpieza de `.part` `> 7` días, verificación de espacio libre y helper de copia con `sync_all`.
12. `crates/core-storage/src/db.rs` (Create): tablas `redb`, inserción local/remota con `GapDetected` y `OriginRevoked`, `delta_after` acotado por bytes, paginación `list_messages`, `revoked_peers`.
13. `crates/core-storage/src/lib.rs` (Create): re-exportaciones públicas.
14. `crates/core-storage/tests/storage_tests.rs` (Create): persistencia, orden UUIDv7/HLC, gaps de secuencia, `u64::MAX`, `delta_after` por presupuesto de bytes, todos los vectores de saneamiento (`../`, `\`, `CON.txt`, `CONIN$`, `\0`, bidi Unicode, `.tar.gz`, colisiones y truncado UTF-8 a 200 bytes), `BLAKE3` y ventana final de 64 KiB.

#### Worker `@core-sync`
15. `crates/core-sync/Cargo.toml` (Create)
16. `crates/core-sync/src/error.rs` (Create): `SyncError`, `SinkError`.
17. `crates/core-sync/src/identity.rs` (Create): generación Ed25519/X.509 (`rcgen` `ring`) y huella SHA-256.
18. `crates/core-sync/src/tls.rs` (Create): `ServerConfig`/`ClientConfig` (`rustls 0.23` `ring`), verificadores estrictos para el canal principal y verificador de emparejamiento para puerto efímero `localchat-pair/2` (omitiendo `notBefore`/`notAfter`).
19. `crates/core-sync/src/protocol.rs` (Create): framing, códigos de error QUIC, enums `ControlMessage`, `BlobRequest`, `BlobResponse`, `PairingMode`, `PairingMessage`.
20. `crates/core-sync/src/discovery.rs` (Create): `mdns-sd` `_localchat._udp.local.`, TXT con `pair_port`, filtro self-discovery, selección de IPv4 privada RFC1918.
21. `crates/core-sync/src/pairing.rs` (Create): puerto UDP efímero de 60 s, QR URI, código manual corto, exporter TLS, SAS de 6 dígitos, `hmac::Mac::verify_slice`, `Zeroizing`, enfriamiento por IP y tope de 5 fallos.
22. `crates/core-sync/src/transfer.rs` (Create): semáforo global `2`, ventanas `quinn::TransportConfig`, lease por `blake3`, validación de ventana final de 64 KiB, caché negativo por par en memoria, *throttling* de progreso.
23. `crates/core-sync/src/sync_engine.rs` (Create): `LocalChatEngine`, trait `BlobSink`, desempate por `device_id`, respaldo `last_addr`, delta bidireccional, revocación y `start()`/`stop()` repetibles.
24. `crates/core-sync/src/lib.rs` (Create): re-exportaciones públicas.
25. `crates/core-sync/tests/sync_integration_tests.rs` (Create): pruebas en `127.0.0.1` con puertos dinámicos y descubrimiento inyectado (sin colisión UDP 5353): emparejamiento QR y manual, rechazo TLS en el canal principal, puerto efímero cerrado/expirado/5 fallos, convergencia delta de 3 nodos con 20 mensajes de 64 KiB (probando batching por bytes `<= 1 MiB`), corte y reanudación O(1) desde `.part`, `PrefixMismatch` y reseteo acotado, `UnavailableAtSource` multi-par, revocación impidiendo reenvío transitivo, y rechazo de tramas/texto/`size_bytes = 4_294_967_297`.

#### Worker `@desktop-app`
26. `crates/desktop-app/Cargo.toml` (Modify stub)
27. `crates/desktop-app/src/sink.rs` (Create): `DesktopBlobSink` sobre `dirs::document_dir()/Transferencia local`, `dunce::canonicalize`, copia segura entre volúmenes / OneDrive.
28. `crates/desktop-app/src/clipboard.rs` (Create): texto e imágenes (`<= 64 MP`) a PNG temporal en staging con limpieza tras envío.
29. `crates/desktop-app/src/links.rs` (Create): parser `url::Url` (`http`/`https` únicamente, recorte de puntuación final).
30. `crates/desktop-app/src/pairing_ui.rs` (Create): textura QR `egui`, listado de anfitriones mDNS en emparejamiento, formulario manual corto (`addr` + `manual_code`), confirmación SAS de 6 dígitos y revocación de pares.
31. `crates/desktop-app/src/app.rs` (Create): hilo cronológico, `ctx.request_repaint()` en eventos, drag-and-drop (rechazo de directorios y `> 4 GiB`), abrir archivo, abrir `Transferencia local`, botón "Reintentar descarga" y pruebas unitarias de `links.rs` y `sink.rs`.
32. `crates/desktop-app/src/main.rs` (Modify stub): logging rotativo redactado (`5 MiB`), runtime `tokio`, arranque `eframe`.

#### Worker `@android-app`
33. `crates/core-ffi/Cargo.toml` (Modify stub): `[lib] name = "core_ffi"`, `bindgen = ["uniffi/cli"]`.
34. `crates/core-ffi/src/lib.rs` (Create): implementación UniFFI de `LocalChatNode`, `PlatformBlobSink` (incl. `OwnedFd` `#[cfg(unix)]` con `FromRawFd`), `UiEventListener`, DTOs y pruebas unitarias de conversión/hex.
35. `crates/core-ffi/src/uniffi_bindgen.rs` (Create): CLI local de `uniffi-bindgen`.
36. `android/settings.gradle.kts`, `android/build.gradle.kts`, `android/gradle.properties` (`android.useAndroidX=true`, `org.gradle.jvmargs=-Xmx2g`) (Create).
37. `android/gradlew`, `android/gradlew.bat`, `android/gradle/wrapper/gradle-wrapper.properties`, `android/gradle/wrapper/gradle-wrapper.jar` (Create).
38. `android/app/build.gradle.kts`, `android/app/proguard-rules.pro` (Create): dependencias fijadas, `packaging { jniLibs { useLegacyPackaging = false } }`.
39. `android/app/src/main/AndroidManifest.xml` (Create): `android:allowBackup="false"`, `dataExtractionRules`, `fullBackupContent`, permisos `INTERNET`, `ACCESS_NETWORK_STATE`, `ACCESS_WIFI_STATE`, `CHANGE_WIFI_MULTICAST_STATE`, `CAMERA` (solicitado en runtime), `<uses-feature android:name="android.hardware.camera" android:required="false" />`, sin `FOREGROUND_SERVICE`.
40. `android/app/src/main/res/values/strings.xml`, `android/app/src/main/res/values/themes.xml`, `android/app/src/main/res/xml/data_extraction_rules.xml`, `android/app/src/main/res/xml/backup_rules.xml`, iconos launcher `mipmap-*/ic_launcher*.xml` (Create).
41. `android/app/src/main/java/com/transferencialocal/MediaStoreBlobSink.kt` (Create): `MediaStore.Downloads` (`RELATIVE_PATH = Environment.DIRECTORY_DOWNLOADS`, `IS_PENDING = 1` -> copia -> `0`, `contentResolver.delete` en error), `open_read_fd` (`detachFd`), `read_chunk` fallback, `blob_exists_with_size` (`SecurityException`/tamaño).
42. `android/app/src/main/java/com/transferencialocal/ChatViewModel.kt` (Create): observador `ProcessLifecycleOwner` con gracia de 20 s en `ON_STOP`, `WifiManager.MulticastLock` (`applicationContext`, `setReferenceCounted(false)`), llamadas FFI en `Dispatchers.IO`, estado `keepScreenOn`.
43. `android/app/src/main/java/com/transferencialocal/MainActivity.kt` (Create): `FLAG_KEEP_SCREEN_ON`, apertura segura de archivos (`Intent.FLAG_GRANT_READ_URI_PERMISSION`, manejo de `ActivityNotFoundException`) y validación `http`/`https` al abrir enlaces.
44. `android/app/src/main/java/com/transferencialocal/ui/ChatScreen.kt` (Create): hilo cronológico, `OpenDocument` + `takePersistableUriPermission`, progreso y botón "Reintentar descarga".
45. `android/app/src/main/java/com/transferencialocal/ui/PairingScreen.kt` (Create): QR local (ZXing), anfitriones mDNS, formulario manual corto, diálogo SAS de 6 dígitos y "Revocar dispositivo".
46. `android/app/src/main/java/com/transferencialocal/ui/QrScannerView.kt` (Create): permiso `CAMERA` runtime + CameraX `ImageAnalysis` (`STRATEGY_KEEP_ONLY_LATEST`, conversión `YUV_420_888` con `rowStride`) hacia ZXing `MultiFormatReader`.
47. `android/build-rust.ps1` (Create): compila `arm64-v8a`, `armeabi-v7a` y `x86_64` con `cargo-ndk` y genera bindings Kotlin con `uniffi-bindgen`.
48. `android/app/src/test/java/com/transferencialocal/UrlValidationTest.kt` (Create): pruebas JVM de validación `http`/`https` y helpers de `MediaStoreBlobSink`.

#### Workers de Verificación y Seguridad
*   **`@verifier`:** revisa diffs, verifica respeto a la matriz de propiedad, ejecuta `cargo test`, `clippy`, build de escritorio, `build-rust.ps1` y `gradlew.bat assembleDebug testDebugUnitTest`.
*   **`@security-reviewer`:** ejecuta `cargo audit`, `osv-scanner scan source -r .` y auditoría semántica enfocada en los criterios *Crítico* / *Alto* definidos en `Non-Functional Requirements` (path traversal, rechazo de tráfico no autenticado, saneamiento de metadatos/URLs, backup Android deshabilitado, límites de memoria/tamaño en streaming).

### Fases y Checkpoints

1.  **Fase 0 — Prerrequisitos + Scaffold:** instalar herramientas faltantes (ver Apéndice), crear workspace y stubs compilables.
2.  **Fase 1A — Núcleo (`@core-storage` + `@core-sync`):** implementar y validar `cargo test -p core-storage -p core-sync`.
3.  **Fase 1B — Interfaces (`@desktop-app` + `@android-app`):** implementar escritorio, `core-ffi` y proyecto Android Studio.
4.  **Fase 2 — Verificación y Seguridad (`@verifier` + `@security-reviewer`):** ejecutar suites, builds y escaneos. Hallazgos *Crítico* o *Alto* bloquean el cierre.
5.  **Fase 3 — Auditoría de deriva:** comparar implementación final contra `docs/designs/local_chat.md` mediante `/egm:egm-drift-report docs/designs/`.

### Plan de Verificación

*   **Compilación y linting:**
    *   `cargo clippy --workspace --all-targets -- -D warnings`
    *   `cargo build -p desktop-app --release`
    *   `.\android\build-rust.ps1` que ejecuta:
        ```powershell
        cargo ndk -t arm64-v8a -t armeabi-v7a -t x86_64 -o android/app/src/main/jniLibs build --release -p core-ffi
        cargo build -p core-ffi --release
        cargo run -p core-ffi --features bindgen --bin uniffi-bindgen -- generate --library target/release/core_ffi.dll --language kotlin --out-dir android/app/src/main/java
        ```
    *   `.\android\gradlew.bat assembleDebug testDebugUnitTest`
*   **Pruebas automatizadas (`cargo test --workspace`):**
    *   `core-storage`: persistencia *append-only*, orden UUIDv7/HLC, detección de gap y conflicto de secuencia, `checked_add` en `u64::MAX`, batching por bytes, saneamiento completo (traversal, `CONIN$`, bidi Unicode, `.tar.gz`, truncado UTF-8, colisiones), `BLAKE3` y ventana final de 64 KiB.
    *   `core-sync`: emparejamiento QR y manual con SAS vinculado al exporter TLS, rechazo en el canal principal sin certificado fijado, puerto efímero cerrado/expirado/5 fallos, convergencia delta de 3 nodos con `>= 17` mensajes de 64 KiB, reanudación O(1) `.part` y `PrefixMismatch`, `UnavailableAtSource` multi-par, revocación contra reenvío transitivo y rechazo de trama `> 1 MiB`, texto `> 64 KiB` y metadato `size_bytes = 4_294_967_297`.
    *   `core-ffi`: conversión de DTOs, parsing hex y errores.
    *   `desktop-app`: validación estricta de URLs (`http`/`https`) y resolución/contención de `DesktopBlobSink`.
    *   `android`: pruebas JVM (`UrlValidationTest`).
*   **Regresiones de la auditoría v0.1.0** (`crates/core-sync/tests/reliability_tests.rs` y pruebas de `core-storage` y `desktop-app`): envíos cruzados, error al guardar, conexión sin mDNS, tercer equipo pendiente, doble instancia, reloj adelantado, archivo modificado, espacio en disco, cambio de red y nuevo emparejamiento tras revocar.
*   **Publicación (`.github/workflows/release.yml`):** la versión sale de `Cargo.toml` y el tag debe coincidir; una versión publicada no se sobrescribe y la ejecución manual nunca publica. El APK `release` se firma en un job aparte, el único con acceso a los secretos. El `.exe` se compila con `crt-static`, sin depender de `VCRUNTIME140.dll`.
*   **Auditoría de seguridad:**
    *   `cargo audit`
    *   `osv-scanner scan source -r .`
    *   Revisión semántica de `@security-reviewer` con cero hallazgos *Crítico* o *Alto* abiertos.

--------------------------------------------------------------------------------

## Appendix: Local Environment Prerequisites (Windows)

Estado verificado en la estación Windows del autor (2026-12-22):

*   **Instalado:** `rustc 1.100.1` (`x86_64-pc-windows-msvc`), `cargo`, Android SDK en `%LOCALAPPDATA%\Android\Sdk` (`platforms`: `android-33`, `android-36.1`, `android-37.0`; `build-tools`: `36.0.0`), JBR de Android Studio (`C:\Program Files\Android\Android Studio\jbr\bin\java.exe`).
*   **Faltante:** `platforms;android-36` (para coincidir con `compileSdk = 36`), Android NDK r27+ (recomendado r28+ o r27 con flags de alineación 16 KB ya incluidos en `.cargo/config.toml`), targets Rust `aarch64-linux-android` y `x86_64-linux-android`, `cargo-ndk`, `cargo-audit` y `osv-scanner`.

Comandos en PowerShell (ajustar la versión exacta de NDK instalada):

```powershell
# 1. Instalar platform android-36 y Android NDK desde Android Studio SDK Manager o sdkmanager
#    (Settings -> Languages & Frameworks -> Android SDK -> SDK Platforms: API 36 / SDK Tools: NDK Side by side)
#    Ejemplo con sdkmanager:
#    sdkmanager "platforms;android-36" "ndk;27.2.12479018"
[Environment]::SetEnvironmentVariable("ANDROID_HOME", "$env:LOCALAPPDATA\Android\Sdk", "User")
[Environment]::SetEnvironmentVariable("ANDROID_NDK_HOME", "$env:LOCALAPPDATA\Android\Sdk\ndk\27.2.12479018", "User")

# 2. Targets Rust para Android (equipos reales ARM64 y emulador x86_64)
rustup target add aarch64-linux-android armv7-linux-androideabi x86_64-linux-android

# 3. Herramientas Cargo para compilación Android y auditoría de dependencias
cargo install cargo-ndk
cargo install cargo-audit

# 4. OSV-Scanner de Google
winget install Google.OSVScanner
```

--------------------------------------------------------------------------------

*Drafted with Elephant-Goldfish Model (EGM)*

---

## Cambios de la v0.3.0

La v0.3.0 reemplaza dos límites de este documento, sin cambiar los mensajes del protocolo ni `DB_SCHEMA_VERSION`:

*   **Borrado local.** El registro conserva `msg_id`, `origin_device` y `origin_seq`, porque la sincronización exige secuencias sin huecos, pero su contenido pasa a ser `DELETED_MARK`. Eso es lo que recibe quien se sincroniza después. Si se encuentran la marca y el original, cada equipo conserva lo suyo. La v0.2.0 muestra la marca como «Mensaje borrado».
*   **Segundo plano en Android.** Un servicio en primer plano opcional (`connectedDevice`) mantiene el motor activo; el `ChatViewModel` vive en `TransferApp`, no en la pantalla.
*   **Confirmaciones.** Tras recibir, un equipo envía un `DeltaRequest` con su vector de versiones. Quien no tiene nada nuevo no responde, y quien lo recibe sabe qué mensajes propios llegaron. Un archivo se da por entregado con `BlobAvailable`; si la conexión se corta justo antes, basta con que QUIC haya confirmado todos sus bytes. La v0.2.0 no confirma al recibir: su entrega se conoce al reconectarse.
*   **Tablas nuevas**, que se crean al abrir una base anterior y que la v0.2.0 ignora: `peer_acks`, `blob_receipts`, `cancelled_blobs` y `nicknames`.

## Borrado sincronizado

Desde la v0.5.0, un mensaje se puede borrar en este equipo, en todos o en algunos. Reemplaza el límite de «borrado local» de la v0.3.0; la marca `DELETED_MARK` sigue igual.

*   **Orden (`DeletionOrder`).** Dice qué mensaje, en qué equipos (`Everywhere` o una lista de hasta 16) y si incluye el archivo. No contiene nada del mensaje, no caduca y no se puede deshacer. `Everywhere` alcanza también a los equipos que se emparejen después. Borrar solo en este equipo no crea ninguna orden.
*   **Respuesta (`DeletionResult`).** Cada equipo alcanzado anota cómo terminó: borrado, archivo borrado, archivo que ya no estaba, archivo que no se pudo borrar o archivo conservado y por qué. Nadie puede responder por otro ante el propio equipo.
*   **Relevo.** Todos los equipos v3 guardan y reenvían órdenes y respuestas, aunque no les toque borrar. Al conectarse comparan un resumen (`DeletionDigest`); si difiere, se envían todo. Las órdenes viajan antes que los mensajes, para que uno borrado no llegue a mostrarse.
*   **Orden antes que mensaje.** Al llegar el mensaje se guarda ya como marca. Su `origin_seq` se registra igual: ni la sincronización ni el cursor del puente se detienen.
*   **Marca sin orden.** Quien borró solo en su equipo entrega la marca a los demás. El que la recibe sin una orden que lo alcance anota el mensaje en `missing_originals` y pide el original a los otros equipos v3 (`OriginalsRequest`). Lo borrado a propósito nunca se anota, así que no vuelve. Las marcas anteriores a la v0.5.0 se consideran intencionales.
*   **Equipos con versiones anteriores.** No reciben órdenes. Si una los alcanza, se les entrega la marca en lugar del contenido que aún no tenían; lo que ya tenían lo borran al actualizarse. La última versión de cada equipo se guarda en `peer_protocol` para avisar en el diálogo.
*   **Archivos.** Una orden remota solo borra un archivo si: consta en `received_files` (la app lo recibió y lo publicó, desde la v0.5.0), ningún otro mensaje lo usa, su `BLAKE3` no cambió y sigue en la carpeta de recibidos (Windows: ruta con los enlaces resueltos dentro del buzón; Android: fila de `MediaStore.Downloads` creada por la app y dentro de `Download/`). El mensaje se borra siempre. La tarea del archivo se guarda en `deletion_file_tasks` en la misma transacción y se retoma al abrir la app.
*   **Varios a la vez (v0.6.0).** Una selección se borra en una sola transacción: hasta 1.024 órdenes con la misma `created_at_ms`, que viajan en la misma trama y cada equipo cumple juntas. Primero se marcan todos los mensajes y después se decide sobre los archivos, así que dos mensajes de la selección con el mismo `blake3` no se bloquean entre sí: el último responde por el archivo y los demás, `Deleted`. Nunca llevan `chosen_file`: también en el propio equipo rigen las reglas estrictas de una orden remota. El motor avisa con un solo `MessagesRemoved`. Ni `localchat/3` ni `DB_SCHEMA_VERSION` cambian; un equipo con la v0.5.x cumple las órdenes de a una y puede responder `KeptShared` por un archivo repetido.
*   **Archivo a medio guardar (v0.6.1).** `record_received_blob` comprueba, en la misma transacción en que lo anota, que el archivo no se haya cancelado y que algún mensaje lo siga usando. Si no, se quita lo recién guardado.
*   **Papelera.** En Windows una orden remota usa `IFileOperation` y cancela si `PreDeleteItem` no trae `TSF_DELETE_RECYCLE_IF_POSSIBLE`: sin Papelera, el archivo se conserva y nunca aparece una pregunta. En Android el borrado es definitivo.
*   **Revocación (v0.6.1).** Las órdenes no van firmadas y otro equipo puede relevarlas, así que cada equipo solo obedece, guarda y releva las de los equipos con los que está emparejado directamente, y rechaza las que llegan a su propio nombre. Un equipo revocado no puede borrar a través de otro, salvo que se haga pasar por un tercero en el que ambos confíen (solo posible con cuatro equipos o más; cerrarlo exige firmar las órdenes con otra versión del protocolo): hay que revocarlo en todos. Riesgo aceptado: cualquier equipo emparejado puede ordenar borrados en los demás.
*   **Tablas nuevas**, que la v0.4.0 ignora sin cambiar `DB_SCHEMA_VERSION`: `deletion_orders`, `deletion_order_index`, `deletion_results`, `deletion_dismissed`, `deletion_file_tasks`, `received_files`, `missing_originals` y `peer_protocol`.

## Puente local (HTTP en 127.0.0.1)

Desde la v0.4.0, permite que otros programas del mismo PC lean el chat y envíen mensajes y archivos. Vive solo en `crates/desktop-app/src/bridge.rs` (`axum`); no cambia Android, `core-ffi`, el protocolo ni `DB_SCHEMA_VERSION`. Lo que envía pasa por `send_text` y `send_attachment`, igual que la ventana: se guarda, se muestra y se sincroniza de la misma forma.

### Seguridad

*   **Apagado por defecto** (`puente=no`, `puente_puerto=41721` en `apariencia.txt`; puerto entre 1024 y 65535). Escucha solo en `127.0.0.1`: no se anuncia por mDNS ni necesita reglas de firewall.
*   **Controles, en este orden:** cabecera `Origin` presente (403), `Host` distinto de `127.0.0.1:<puerto>` o `localhost:<puerto>` (403), `POST` sin `Content-Type: application/json` (415) y `Authorization: Bearer <token>` ausente o incorrecto (401, comparación en tiempo constante). Los dos primeros impiden que una página web use el puente desde el navegador.
*   **Token:** 32 bytes de `OsRng` en hexadecimal. El archivo nace con permisos solo para el usuario actual y sin herencia, y se reemplaza de una vez. Al cambiarlo, el anterior deja de servir de inmediato. Al copiarlo no queda en el historial del portapapeles de Windows, y `redact_log_text` lo oculta en los registros.
*   **Límites:** 128 KiB por petición en `/messages` y 16 KiB en `/files`, 8 peticiones a la vez (la siguiente recibe 503) y 30 s para recibir una petición o responder una consulta. Un envío no se corta por tiempo ni porque el programa cuelgue, porque podría completarse igual y un reintento lo duplicaría.
*   **Cierre:** el puente se detiene antes que `engine.stop()`, dentro de los mismos 3 s. Una copia a medias se cancela y no se envía.
*   **Riesgo aceptado:** quien tenga el token puede leer todo el historial y enviar cualquier archivo local que el usuario pueda leer. Los programas que ya corren con ese usuario pueden leer el archivo del token.

### Direcciones

Las respuestas son JSON; los errores tienen la forma `{"error": "motivo"}`. Los campos y parámetros desconocidos se rechazan con 400.

| Dirección | Uso |
|---|---|
| `GET /health` | `status`, `version`, `device_id`, `display_name`, `sync_port`, `last_origin_seq` y `peers` (`device_id`, `display_name`, `online`, `last_origin_seq`). |
| `POST /messages` | `{"text": "…"}`, hasta 65536 bytes, con Markdown básico. Devuelve 201 y el mensaje. |
| `POST /files` | `{"path": "C:\\…\\a.png", "caption": "…", "copy_to_inbox": true}`. Devuelve 201 y el mensaje. |
| `GET /messages` | Lista mensajes. Filtros: `limit` (1 a 200; 50 si falta), `only_remote`, `origin_device` y `since_ms`. Cursores, solo uno a la vez: `after_origin_seq`, `after_id` o `before_id`. |

Cada mensaje trae `msg_id`, `origin_device`, `origin_name`, `origin_seq`, `is_local`, `created_at_ms` y `type`: `text` (con `text`) o `file` (con `file`: `name`, `size_bytes`, `mime_type`, `blake3`, `caption`, `state`, `received_bytes` y `path`).

### Consultar sin perder ni repetir mensajes

1.  Con `GET /health`, tomar de `peers` el `device_id` de cada equipo Android. Para leer solo lo que llegue desde ahora, partir de su `last_origin_seq`; para leer todo, partir de `0`.
2.  Repetir `GET /messages?origin_device=<device_id>&after_origin_seq=<n>`, guardando cada vez `next_after_origin_seq` como el nuevo `<n>`. Si `has_more` es `true`, volver a pedir de inmediato. `next_after_origin_seq` también avanza sobre los mensajes borrados, que no aparecen en la lista.
3.  Hacerlo por separado para cada equipo.

Desde la v0.5.0 otro equipo puede borrar mensajes, y el puente no lo anuncia:

*   Un programa no se entera de que se borró algo que ya leyó.
*   Si espera un archivo y la consulta de ese mensaje devuelve una lista vacía, el mensaje se borró: debe dejar de esperar.
*   Si a este PC llegó primero la marca de un mensaje y después se recuperó el original, el mensaje aparece en el chat, pero un cursor que ya pasó ese número no lo entrega.

`after_id` y `since_ms` sirven para recorrer el historial, no para esperar respuestas: un mensaje escrito sin conexión llega con un `msg_id` y una fecha anteriores a otros ya leídos, y se perdería.

Un mensaje con archivo llega antes que el archivo. Mientras `file.state` no sea `available`, `path` es `null`: hay que volver a pedir ese mensaje (`after_origin_seq=<origin_seq - 1>&limit=1`). Los otros estados son `pending`, `downloading`, `cancelled`, `unavailable_at_source`, `source_changed` y `missing` (estaba completo, pero ya no está en el disco).

### Envío de archivos

*   Con `copy_to_inbox` en `true` se envía una copia guardada en la carpeta de recibidos, así que el original se puede borrar o cambiar enseguida. Con `false` se comparte el original, que debe seguir en su lugar hasta que los demás equipos lo descarguen.
*   Se rechazan con 400 las rutas relativas, de red (también las unidades asignadas, como `Z:`), de dispositivo, con flujos alternativos (`archivo:otro`) y las carpetas; con 403 los enlaces simbólicos, lo que en realidad está fuera de los discos del PC y los archivos internos de la app. Si el archivo no existe responde 404, si supera 4 GiB 413 y si falta espacio 507.
*   Si otro programa tiene el archivo bloqueado responde **423**: basta con cerrarlo y reintentar.

## Acceso remoto (MCP a través de un relevo propio)

Desde la v0.7.0, asistentes de internet como Claude o Antigravity pueden enviar mensajes al chat; desde la v0.7.1, también archivos y pantallazos. Desde la v0.8.0, los mensajes y los archivos que escriben llegan directo a cada equipo vinculado, también a Android fuera de casa. No cambia `localchat/3` ni `DB_SCHEMA_VERSION`.

```text
Asistente ── HTTPS (MCP + OAuth) ──▶ relay-worker (Cloudflare de la persona) ◀── WSS que abre cada equipo ── core-relay ──▶ LocalChatEngine
                                                                                                              PC y Android ◀── LAN ──▶
```

### Piezas

*   **`relay-worker/`:** un Worker con `@cloudflare/workers-oauth-provider` y el SDK oficial de MCP, y un único Durable Object (`Relay`) que mantiene las conexiones y la cola (`queue.ts`), cifrada por equipo (`seal.ts`). Cada persona lo instala en su cuenta; nadie opera uno compartido.
*   **`crates/core-relay`:** la conexión saliente (`tokio-tungstenite` con `rustls` y `ring`), la vinculación y la entrega de lo que espera en la cola. Lo comparten el PC y Android, para que ambos escriban el mismo mensaje.
*   **`crates/desktop-app/src/relay.rs`:** lo que solo puede hacer el PC. `relay_audit.rs` escribe el registro.

### Cola (v0.8.0)

*   **Un origen más del historial.** El relevo tiene su propio `DeviceId` y numera sin huecos. Todos los equipos guardan el mismo `MessageRecord` (`ingest_external`), así que si un mensaje llega por el relevo y por la LAN, el segundo es `Duplicate`. En el chat ese origen se llama «Asistentes».
*   **Marcas vacías.** De cada número queda para siempre su `msg_id` y su fecha. Un equipo vinculado después, o que volvió pasados los 7 días, recibe `DELETED_MARK` en su lugar, y el mecanismo de originales faltantes de `localchat/3` lo completa si otro equipo lo tiene.
*   **Entrega.** Al conectarse, el equipo dice hasta qué número tiene y de cuáles le falta el archivo. Recibe de a uno y confirma cuando el mensaje y su archivo están guardados. Cuando confirman todos, el contenido se borra del relevo.
*   **Cifrado.** X25519, HKDF-SHA-256 y AES-256-GCM. La clave privada de cada equipo no sale de él: en Windows está en `relay_token` y en Android en `relay_link`, cifrado con el Keystore. `testdata/relay_seal.json` comprueba que ambos lados se entienden.
*   **Compatibilidad.** Con un PC v0.7 vinculado, el relevo funciona como antes, solo a través del PC: esa versión guarda como propio lo que se le pide y los demás equipos lo tendrían dos veces.
*   **Vincular un Android.** El PC pide un código de 32 bytes, de un uso y 5 minutos, y lo muestra como QR. Nunca lleva la clave única. Solo el PC puede pedir códigos o quitar equipos.
*   **Android en segundo plano.** `ConnectionService` mantiene la conexión, `RelayCheck` la comprueba cada 10 minutos y `RelayWorker` revisa la cola cada 15, por si Android cerró el servicio. `BootReceiver` la recupera al reiniciar.

### Decisiones

*   **Herramientas fijas:** `listar_equipos`, `enviar_mensaje`, `enviar_archivo` y `sacar_pantallazo`. No hay forma de leer el chat, listar archivos ni ejecutar nada, y ninguna acepta direcciones web.
*   **`enviar_archivo`, dos modos.** `carpeta_pc`: un nombre dentro de la carpeta de recibidos (`find_in_inbox`); se envía el original, sin copiarlo. Se comprueba la ubicación real, con los enlaces resueltos, y todo fallo da la misma respuesta. `contenido_nube`: hasta 1,5 MiB en texto o base64, que se decodifica en el relevo y va a la cola; en Windows se guarda con Mark of the Web.
*   **`sacar_pantallazo`, sin preguntar** (`screenshot.rs`, GDI). Se rechaza si Windows no confirma que la sesión está desbloqueada (`WTSSessionInfoEx`) y que el escritorio activo es el normal (`OpenInputDesktop`), antes y después de capturar; también si sale completamente negro. El PNG completo solo va por la red local. Con `incluir_vista_previa`, el asistente recibe además un JPEG de hasta 1280 px y 350 KiB, salvo que esté apagado en Ajustes (`remoto_vista=no`).
*   **Sin aprobaciones en el PC.** Se vincula una vez en el navegador, con la clave única (`OWNER_KEY`, secreto de Cloudflare de 24 caracteres o más). No se crea sesión: la clave se pide en cada vinculación, así que ninguna página puede aprobar en nombre del dueño. Diez intentos fallidos desde una red la frenan diez minutos.
*   **Sin registro abierto (DCR).** Los asistentes se identifican con CIMD, que comprueba su dominio. La página advierte si no es `claude.ai`, `chatgpt.com` ni `antigravity.google`. Hasta que la clave es correcta no se escribe ninguna autorización.
*   **Revocación inmediata.** Cada llamada comprueba en el Durable Object que el asistente siga vinculado; no depende de que caduque el token ni de cuánto tarde KV en propagarse. La sesión de cada asistente dura un año desde su último uso.
*   **Identidad del PC.** La clave única se usa una vez y se cambia por un token propio de 32 bytes, guardado junto a su dirección en `relay_token` (solo legible por el usuario). El relevo solo guarda su SHA-256. Hay un solo PC por relevo: el último vinculado reemplaza al anterior.
*   **Etiqueta.** Cada equipo antepone `[Nombre]`, elegido al vincular, y la pone en una línea aparte si el texto empieza con un título, una lista o similar.
*   **Límites:** por asistente, 20 consultas y 15 mensajes por minuto, y 100 mensajes por hora; 5 archivos por minuto y 30 por hora; 2 pantallazos por minuto y 10 por hora; 40 llamadas por minuto en total. El PC aplica además los suyos: 60 llamadas y 6 pantallazos por minuto, y 4 a la vez.
*   **Registro.** Una línea JSON por llamada: quién, qué, tamaño, nombre del archivo, si vio el pantallazo y resultado; nunca el contenido. Si no se puede escribir, la llamada se rechaza. Rota al llegar a 1 MiB.
*   **Respuesta incierta.** Si la conexión se corta después de entregar la llamada, el asistente recibe que «puede que sí» se haya hecho. El relevo no reintenta, para no duplicar mensajes.
*   **Costo en reposo.** El PC envía `ping` cada 30 s y Cloudflare responde sin despertar el objeto. `GET /mcp` devuelve 405, así que ningún asistente deja conexiones abiertas. Sin `ping` durante 75 s, el PC se da por desconectado.
*   **Riesgo aceptado:** Cloudflare descifra el tráfico y podría leer lo que envían los asistentes y las vistas previas. Un pantallazo muestra todo lo que esté a la vista, y un texto malicioso que lea el asistente podría inducirlo a pedir uno; quedan el límite, el registro y la copia que llega al chat. El relevo solo guarda cifrado lo que está pendiente y tiene los registros apagados. Quien obtenga la clave única puede vincular un asistente o reemplazar al PC.

## Cambios de la v0.6.1 y la v0.6.2

Resultado de una auditoría. No cambian los mensajes del protocolo ni `DB_SCHEMA_VERSION`.

*   **Historiales largos.** Cada conexión tiene una tarea que envía borrados, historial y originales; el lector solo anota lo que pidió el otro equipo. Antes, dos equipos con mucho pendiente dejaban de leer para enviar y se esperaban para siempre. El historial ocupa como máximo 4 lugares de los 64 del canal, para no dejar fuera los mensajes nuevos.
*   **Emparejamiento.** Un `device_id` ya emparejado no puede volver con otro certificado sin revocarlo antes. Ocupar la ventana más de 500 ms sin presentarse cuesta 5 s de espera a esa IP. Un QR solo puede llevar a una dirección de la red local.
*   **Archivos recibidos.** El tipo MIME sale de la extensión; el declarado por el otro equipo solo cuenta si no la tiene. Lo descargado se renombra antes de publicarlo, para que un resto que Windows no deje borrar nunca se reutilice.
*   **Instalar `.apk` en Android (desde la v0.5.1).** `ApkInstaller` usa `PackageInstaller.Session` y el permiso `REQUEST_INSTALL_PACKAGES`; Android siempre pide confirmar. Desde la v0.6.1 comprueba el `BLAKE3` de los mismos bytes que entrega a Android.
*   **Compartir hacia la app.** Solo se aceptan las direcciones que vienen en el `ClipData` del `Intent` con permiso de lectura: son las que Android comprobó que la otra app podía dar.
*   **Puente local.** Hasta 64 conexiones abiertas y 30 s para enviar las cabeceras. La carpeta de recibidos no puede contener los datos de la app.
