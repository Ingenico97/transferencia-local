# Transferencia Local

Aplicación personal y liviana de mensajería y transferencia de archivos en **red local (LAN/Wi-Fi)** para Windows y Android, sin cuentas de usuario, sin servidores en la nube y sin tráfico hacia internet.

👉 **[Descargar última versión (Windows + Android)](https://github.com/Ingenico97/transferencia-local/releases/latest)**

> En pantallas angostas o celulares, GitHub oculta la barra lateral derecha de *Releases*: usa el enlace directo de arriba para descargar el `.zip` de Windows o el `.apk` de Android.

---

## Instalación rápida (sin herramientas de programación)

### 1. Windows 10 / 11
1. Descarga **`TransferenciaLocal-windows-x64.zip`** desde la [última versión en Releases](https://github.com/Ingenico97/transferencia-local/releases/latest).
2. Descomprime el `.zip` en cualquier carpeta y abre **`TransferenciaLocal.exe`** (no requiere Python, Node, VS Code ni Rust).
3. Si Windows muestra el aviso de **SmartScreen** (*"Windows protegió su PC"*), haz clic en **Más información → Ejecutar de todas formas**. Esto ocurre porque el ejecutable no lleva un certificado comercial pago; se compila abiertamente en GitHub Actions y puedes comprobar su integridad con **`SHA256SUMS.txt`**.
4. Cuando Windows pregunte por el Firewall en tu red Wi-Fi **privada**, permite el acceso (o añade una regla para el puerto UDP `41720`).

Los archivos recibidos llegan directamente a **`Documentos\Transferencia local`**.

### 2. Android 10 o superior (celular y tablet)
1. Descarga **`TransferenciaLocal-android.apk`** en tu dispositivo desde la [última versión en Releases](https://github.com/Ingenico97/transferencia-local/releases/latest).
2. Abre el archivo para instalarlo (si Android lo pide, autoriza *"Instalar aplicaciones desconocidas"* para tu navegador o gestor de archivos). No necesitas cable USB ni Android Studio.

Los archivos recibidos llegan directamente a la carpeta **`Descargas`** mediante `MediaStore.Downloads`.

### 3. Emparejar tus dispositivos (una sola vez)
1. Conecta ambos equipos al **mismo Wi-Fi** y abre la aplicación.
2. En un equipo pulsa **Emparejar** (se abre una ventana de 60 s con código QR y código manual de 8 caracteres).
3. En el otro equipo pulsa **Emparejar → Escanear QR** (o elige el equipo detectado / ingresa `IP:puerto` y el código manual).
4. Comprueba que el código de **6 dígitos (`XXX-XXX`)** sea idéntico en ambas pantallas y pulsa **Aceptar** en los dos.

Una misma red puede conectar hasta **5 dispositivos** (4 pares remotos por equipo). Para sincronizar 3 equipos en malla aunque uno esté apagado, empareja los 3 pares entre sí (`PC ↔ Celular`, `PC ↔ Tablet`, `Tablet ↔ Celular`).

---

## Privacidad y seguridad

- **100% independiente por instalación:** cada persona que descarga la app genera su propia base de datos vacía (`redb`), identificador único (`DeviceId`) y certificado autofirmado Ed25519/X.509. No existen claves compartidas ni datos del autor dentro del programa.
- **Aislado incluso en Wi-Fi compartido:** el canal de sincronización (`localchat/1`) usa **mTLS con certificados fijados** sobre QUIC (`quinn` + `rustls`). Cualquier otro equipo en tu misma red (incluso si instala esta misma app) es rechazado en el *handshake* TLS salvo que tú actives el emparejamiento de 60 s y confirmes el código de 6 dígitos en tu pantalla. *(Por mDNS en la LAN solo se anuncia el nombre del equipo y el puerto UDP para descubrirse; nunca mensajes, nombres de archivos ni claves.)*
- **Cero nube y cero caché duplicado:** los mensajes se guardan solo localmente en `redb`, los archivos se verifican con `BLAKE3` en streaming (`64 KiB` por chunk) con reanudación `.part`, y en Android `allowBackup` está deshabilitado para no subir tu base ni claves a Google Drive.
- **Controles de seguridad incluidos:** saneamiento estricto de nombres de archivo contra *path traversal*, validación de enlaces (`http`/`https` únicamente), y apertura segura de carpeta contenedora en lugar de ejecución directa para archivos ejecutables en Windows.

---

## Arquitectura

- **`crates/core-storage`**: base embebida ACID `redb` (100% Rust, sin C), log *append-only* ordenado por UUIDv7/HLC, vector de versiones contiguo, saneamiento de rutas y streaming `BLAKE3`.
- **`crates/core-sync`**: transporte QUIC LAN-only (`quinn`), `rustls 0.23` (`ring`), descubrimiento `mdns-sd`, emparejamiento en puerto UDP efímero separado, sincronización delta acotada por bytes y transferencias reanudables con verificación de ventana final de 64 KiB.
- **`crates/desktop-app`**: interfaz nativa Windows en `egui`/`eframe`.
- **`crates/core-ffi`**: puente UniFFI `0.28` (`arm64-v8a` y `x86_64` con alineación ELF de 16 KB).
- **`android/`**: aplicación Jetpack Compose con `MediaStore.Downloads`, CameraX/ZXing local, `ProcessLifecycleOwner` y `FLAG_KEEP_SCREEN_ON` durante transferencias activas.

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
2. Compila las librerías Rust (`arm64-v8a` y `x86_64`) y genera los bindings Kotlin:
   ```powershell
   powershell -ExecutionPolicy Bypass -File .\android\build-rust.ps1
   ```
3. Abre la carpeta `android/` en Android Studio, selecciona **Gradle JDK 21**, sincroniza Gradle y ejecuta **Run**.

### Pruebas y auditoría de seguridad
```powershell
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo audit
osv-scanner scan source -r .
```

## Licencia

Distribuido bajo licencia [MIT](LICENSE).
