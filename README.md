<a id="inicio"></a>

<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="android/app/src/main/res/drawable-nodpi/waboo_banner.png">
    <img src="server/web/wordmark.png" width="360" alt="WabooCast">
  </picture>
</h1>

<p align="center">
  <strong>Tu biblioteca en el PC. La película en Android TV. El mando en el móvil.</strong>
</p>

<p align="center">
  <a href="#primeros-pasos">Primeros pasos</a> ·
  <a href="#instalacion">Instalación</a> ·
  <a href="#reproduccion">Reproducción</a> ·
  <a href="#diagnostico">Diagnóstico</a> ·
  <a href="#desarrollo">Desarrollo</a>
</p>

WabooCast reproduce en Android TV los vídeos y la música que guardas en tu ordenador. El PC sirve los archivos por la red local y el navegador te permite elegir el siguiente episodio, cambiar de pista o ajustar los subtítulos. Con **Watch Party** también puedes ver el vídeo en el navegador, sincronizado con la tele.

<a id="primeros-pasos"></a>

## Tu primera película

<img align="right" src="android/app/src/main/res/drawable-nodpi/waboo_waiting.png" width="120" alt="Mascota de la pantalla de espera de WabooCast TV">

Si ya tienes el ejecutable y la app instalada, conecta el PC y la tele a la misma red. Si partes del código fuente, empieza por la [instalación](#instalacion).

1. **En el PC**, abre `waboocast.exe`. En Windows se abre el [mando web local](http://127.0.0.1:8080/) y la consola muestra un PIN de 4 a 6 dígitos. Deja la consola abierta.
2. **En Android TV**, abre **WabooCast TV** y pulsa **Buscar servidor automáticamente**. Introduce el PIN y selecciona **Conectar**.
3. **En el mando web**, pulsa **Elegir archivos en el PC**. Selecciona uno o varios vídeos en el explorador de Windows. Elige un título en **Cola** y pulsa **Reproducir**.
4. **En el móvil**, escanea el código de **Móvil (QR)** del panel del PC. Desde ahí puedes pausar o cambiar de episodio sin instalar otra app.

> [!TIP]
> ¿Quieres probarlo sin tele? Añade un archivo a la cola y activa **Watch Party**. El navegador funciona como reproductor local mientras la TV está desconectada.

> [!CAUTION]
> El código QR incluye el PIN de emparejamiento. Si compartes una captura del panel, oculta ambos.

<a id="instalacion"></a>

## Instalación desde el código fuente

Estos pasos usan PowerShell en Windows. Si ya tienes el repositorio, abre una terminal en su carpeta raíz y pasa al primer componente que necesites.

```powershell
git clone --branch develop https://github.com/AlfonsoBlb99/WabooCastTV.git
cd WabooCastTV
```

<details>
<summary><strong>¿Git muestra un error de formato al descargar o publicar cambios?</strong></summary>

Este repositorio usa **SHA-256**. Comprueba el formato de tu copia y la rama que sigue con estos comandos.

```powershell
git rev-parse --show-object-format
git status --short --branch
```

En una copia recién clonada verás `sha256` y `develop...origin/develop`. Si tu copia anterior usa `sha1`, consérvala con sus cambios locales y clona el proyecto en otra carpeta antes de trasladarlos.

</details>

| Componente | Necesitas | Resultado |
| --- | --- | --- |
| Servidor y mando web | Rust con Cargo, herramientas de compilación de C++ y Windows SDK | Un ejecutable con la interfaz web integrada |
| Análisis y conversión de medios | `ffprobe` y `ffmpeg` en el `PATH` | Detección de pistas, miniaturas y transcodificación |
| Cliente de TV | JDK 17 y Android SDK 34 | APK de depuración para Android 6.0 o posterior |
| Pruebas web | Node.js con `node --test` | Pruebas de sincronización de Watch Party |

### 1. Compila el servidor

```powershell
Get-Command cargo, ffmpeg, ffprobe
cargo build --release --locked
.\target\release\waboocast.exe
```

Abre [el panel local](http://127.0.0.1:8080/) si el navegador no se inicia. Para detener el servidor, pulsa <kbd>Ctrl</kbd> + <kbd>C</kbd> en la consola.

<details>
<summary><strong>Opciones de arranque y ejemplos con varios archivos</strong></summary>

Puedes cargar la cola al arrancar. Sustituye las rutas por las de tus archivos y mantén las comillas si contienen espacios.

```powershell
.\target\release\waboocast.exe "D:\Series\Episodio 01.mkv" "D:\Series\Episodio 02.mkv"
```

| Opción | Uso |
| --- | --- |
| `-b`, `--bind` | Dirección de escucha. En Windows se usa `0.0.0.0` y en otros sistemas, `127.0.0.1`. |
| `-p`, `--port` | Puerto HTTP. El valor inicial es `8080`. |
| `--pin` | Fija un PIN de 4 a 6 dígitos. Si lo omites, se genera uno al arrancar. |
| `--no-browser` | Evita la apertura automática del navegador en Windows. |
| `--help` | Muestra la ayuda del ejecutable. |

Para probar el panel solo en el PC y utilizar otro puerto, ejecuta el siguiente comando y abre [el puerto 9090](http://127.0.0.1:9090/).

```powershell
.\target\release\waboocast.exe --bind 127.0.0.1 --port 9090 --no-browser
```

</details>

### 2. Instala el cliente de Android TV

Indica la ubicación del SDK mediante `ANDROID_HOME` o la propiedad `sdk.dir` de `android/local.properties`. Abre otra terminal en la raíz y usa el Gradle Wrapper incluido.

```powershell
.\android\gradlew.bat -p android assembleDebug
```

El APK se genera en `android/app/build/outputs/apk/debug/app-debug.apk`. Si tienes las herramientas de plataforma del SDK en el `PATH` y la tele está conectada y autorizada para depuración, puedes instalarlo con ADB.

```powershell
adb devices
adb install -r .\android\app\build\outputs\apk\debug\app-debug.apk
```

Abre **WabooCast TV** en la tele y [conecta el servidor](#primeros-pasos).

> [!IMPORTANT]
> Para conectar desde otro dispositivo, usa la IP del PC en la red local. Por ejemplo, si el PC tiene la dirección `192.168.1.10`, escribe `192.168.1.10:8080` en la tele. La dirección `127.0.0.1` siempre apunta al dispositivo en el que la escribes.

<a id="reproduccion"></a>

## Durante la reproducción

| Quieres… | En el mando web | En Android TV |
| --- | --- | --- |
| Moverte por una escena | Usa la barra de progreso o salta **±3 s**. | Pulsa una flecha para mostrar los controles y salta **±10 s**. |
| Pasar al siguiente episodio | Elige el título en **Cola** o pulsa **Siguiente**. | Usa **Siguiente** en el reproductor. |
| Cambiar de idioma | Elige una pista de audio disponible. | Abre **Audio** y selecciona la pista. |
| Leer subtítulos | Selecciona una pista o añade un archivo externo. | Abre **Subtítulos** para elegir una pista o desactivarlos. |

### Subtítulos y desfase

Guarda el subtítulo junto al vídeo y pulsa **Subtítulos → Buscar en carpeta**. También puedes arrastrar un archivo `.srt` o `.ass` al panel.

```text
Películas/
├── Viaje.mkv
└── Viaje.srt
```

- Si el texto aparece medio segundo **antes** del diálogo, introduce `0.5` en **Desfase SRT** y pulsa **Ajustar**. Para adelantarlo medio segundo, usa `-0.5`.
- Para mantener el idioma al pasar al siguiente episodio, elige **Idioma preferido al cambiar de vídeo** en el panel de subtítulos.
- Si un ASS pierde sus estilos en la tele, activa **Burn-in** para integrar el texto en la imagen. El PC tendrá que convertir el vídeo.

### Watch Party

Activa **Watch Party** en la barra superior. Con la TV conectada, el navegador sigue la posición de reproducción que comunica el televisor. Si ambos están en la misma habitación, silencia el audio del PC desde el reproductor web para evitar el eco.

> [!NOTE]
> Cuando un archivo es compatible, el servidor puede enviarlo directamente. Si necesita conversión, WabooCast prueba los codificadores H.264 de NVIDIA, Intel y AMD y puede usar `libx264` en la CPU.[^conversion]

<a id="diagnostico"></a>

## Si algo falla

Comprueba primero si el servidor responde desde el propio PC.

```powershell
Invoke-RestMethod http://127.0.0.1:8080/health
```

La respuesta incluye la versión, el número de archivos en cola (`files_loaded`) y el codificador elegido (`hw_encoder`).

| Síntoma | Qué comprobar |
| --- | --- |
| La TV no encuentra el PC | Ejecuta `ipconfig` y prueba la IPv4 del adaptador activo con el puerto del servidor. Si funciona, revisa la detección por UDP `45880` y mDNS `5353`. |
| El mando funciona en el PC pero no en el móvil | Abre en el móvil la dirección del PC seguida de `/health`. Revisa la red de invitados, el aislamiento entre dispositivos y el acceso al puerto TCP `8080` en la red privada. |
| El PIN ha dejado de funcionar | Consulta el PIN de la consola actual. Al reiniciar el servidor puede cambiar. |
| La TV muestra **Cola vacía** | Añade un archivo en el mando web. Incluso si lo pides desde el móvil, el explorador se abre en el PC con Windows. |
| El vídeo se entrecorta | Comprueba `hw_encoder`, prueba un vídeo compatible con reproducción directa y desactiva **Burn-in** si no necesitas conservar estilos. |

<details>
<summary><strong>Conexión por Tailscale</strong></summary>

Si el PC detecta una IP de Tailscale, el panel muestra la dirección y ofrece un QR para esa red. Conecta los dispositivos a la misma red privada de Tailscale y escribe en la TV la IP del PC con el puerto configurado. Para el móvil, selecciona **Móvil (QR) → Tailscale**.

</details>

> [!WARNING]
> El servidor usa HTTP. Limita el acceso a dispositivos de confianza en la red local o en tu red privada. Evita publicar el puerto del servidor en Internet.

<a id="desarrollo"></a>

## Desarrollo

```mermaid
flowchart LR
    Files["Archivos del PC"] --> Server["Servidor Rust"]
    Server -->|"Vídeo y audio por HTTP"| TV["Android TV · Media3"]
    TV -->|"Estado de reproducción"| Server
    Web["Mando web"] <-->|"Órdenes y estado"| Server
    Server -->|"Watch Party"| Web
```

| Si quieres modificar… | Empieza aquí |
| --- | --- |
| Arranque, rutas HTTP y sesiones | [main.rs](server/src/main.rs) · [auth.rs](server/src/auth.rs) |
| Cola y sincronización | [queue.rs](server/src/queue.rs) · [playback.rs](server/src/playback.rs) · [websocket.rs](server/src/websocket.rs) |
| Formatos, conversión y subtítulos | [media.rs](server/src/media.rs) · [transcode.rs](server/src/transcode.rs) · [subtitles.rs](server/src/subtitles.rs) |
| Mando y Watch Party | [HTML](server/web/index.html) · [CSS](server/web/styles.css) · [JavaScript](server/web/app.js) |
| Reproductor y detección de servidores | [MainActivity.kt](android/app/src/main/java/com/waboocast/tv/MainActivity.kt) · [LanDiscovery.kt](android/app/src/main/java/com/waboocast/tv/LanDiscovery.kt) |
| Identidad visual | [Guía de marca](docs/WabooCast-marca.html) · [Recursos de Android TV](android/app/src/main/res/drawable-nodpi/) |

El servidor incorpora la interfaz web durante la compilación. Si modificas el HTML, el CSS o el JavaScript, recompila el ejecutable y reinicia el servidor para ver los cambios.

### Pruebas

```powershell
cargo test --locked
node --check server/web/app.js
node --check server/tests/watch-party.test.cjs
node --test server/tests/watch-party.test.cjs
.\android\gradlew.bat -p android testDebugUnitTest assembleDebug
```

<details>
<summary><strong>Comprobación manual con una TV y un móvil</strong></summary>

- [ ] Conectar la TV con el PIN y abrir el mando del móvil mediante el QR.
- [ ] Añadir dos vídeos y pasar al segundo desde el móvil.
- [ ] Pausar con el mando de la TV y comprobar que el panel refleja la pausa.
- [ ] Activar un SRT y verificar el ajuste de medio segundo.
- [ ] Abrir Watch Party y comprobar que el navegador sigue a la tele al avanzar.

</details>

[^conversion]: El contenedor por sí solo no determina la compatibilidad. La [selección de reproducción directa](server/src/media.rs) también evalúa los códecs, el perfil de vídeo y las pistas de audio.

---

<p align="center">
  <img src="server/web/mascot.png" width="44" alt=""><br>
  <a href="LICENSE">Licencia MIT</a> · <a href="#inicio">Volver arriba</a>
</p>
