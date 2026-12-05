# facecam-vcam — Elgato Facecam / Facecam 4K como cámara virtual en Arch Linux + Wayland

Reescritura en **Rust** de [ubuntu-elgato-facecam](https://github.com/Aaronontheweb/ubuntu-elgato-facecam)
pensada para **Arch Linux** con **Wayland** (Hyprland, sway, niri, river, KDE Plasma, GNOME).

La Facecam entrega formatos que muchas apps no aceptan (la original solo da `UYVY`). Este
programa copia el video de la cámara con ffmpeg a un dispositivo **v4l2loopback**
(`/dev/video10`, «Facecam Virtual») en `yuv420p`, que Chrome, Firefox, Zoom, Teams, Discord y OBS
usan sin problemas.

## ¿Por qué Rust y no Go?

| | Rust | Go |
|---|---|---|
| Bandeja en Wayland | [`ksni`](https://crates.io/crates/ksni): StatusNotifierItem puro en Rust sobre D-Bus, el más maduro | `fyne.io/systray` también funciona, pero ksni da más control (estado de atención, tooltips, íconos ARGB, arranque antes que el panel) |
| ioctls V4L2 | `#[repr(C)]` + `libc::ioctl`, layout verificado en compilación | posible con `unsafe`/`syscall`, más incómodo |
| Proceso hijo | `PR_SET_PDEATHSIG` vía `pre_exec`: si el demonio muere, ffmpeg muere | requiere `SysProcAttr.Pdeathsig` (equivalente) |
| Empaquetado Arch | `cargo` es el estándar de los PKGBUILD de Rust; binario de ~4 MB, sin runtime | igual de simple |

Las dos opciones servían. Elegí Rust porque la bandeja (lo más delicado en Wayland) tiene mejor
soporte, las estructuras V4L2 se pueden comprobar al compilar y el binario no tiene runtime ni GC.

## Qué cambia respecto del original

| Problema en el original (Ubuntu) | Acá |
|---|---|
| `sudo modprobe` desde la app: en Wayland, sin terminal, el pedido de contraseña no aparece | el módulo se carga al arrancar (`modules-load.d`) con opciones en `modprobe.d`; para recrearlo se usa **polkit** (`pkexec`), que muestra el diálogo gráfico |
| Bandeja PyQt5 (XEmbed / `QSystemTrayIcon`), que en Wayland depende de cada escritorio | **StatusNotifierItem** nativo por D-Bus: KDE, GNOME (extensión AppIndicator), waybar, ironbar… |
| Detección leyendo la salida de `v4l2-ctl` y fija a 1280x720 UYVY | sysfs + ioctls V4L2 propios. Detecta el modelo por USB (vendor `0fd9`), lista formatos, resoluciones y fps, y **elige el mejor formato** (NV12 › YUYV › UYVY › MJPEG) para la resolución pedida. Reconoce cualquier modelo cuyo nombre contenga «Facecam» (original, MK.2, Pro, 4K) |
| Sin reconexión: si desenchufás la cámara hay que reiniciar | **hot-plug**: detecta la desconexión, para ffmpeg y vuelve a arrancar al reconectar. Si ffmpeg falla, reintenta con espera creciente (2→30 s) y muestra el error real de ffmpeg |
| `apt`, `dpkg`, `python3-pyqt5` | paquete **pacman** (`makepkg -si`) con unidad **systemd --user**, `.desktop`, polkit y módulo |
| Sin control externo | `facecam-vcam start/stop/toggle/status` por socket: sirve para atajos de Hyprland/sway y para un **módulo de waybar** |
| Instancias duplicadas peleando por `/dev/video10` | una sola instancia (el socket hace de lock) |

## Instalación

```bash
git clone https://github.com/Oarrrr/facecam-4k-elgato.git
cd facecam-4k-elgato
./install.sh
```

`install.sh` (corrélo como tu usuario, **no** con sudo):

1. instala `base-devel` y los **headers de tu kernel** (`linux-headers`, `linux-zen-headers`,
   `linux-lts-headers`…; DKMS los necesita para compilar v4l2loopback),
2. construye e instala el paquete con `makepkg -si`, que trae `ffmpeg` y `v4l2loopback-dkms`,
3. carga `v4l2loopback` (te avisa si ya estaba cargado con otras opciones, por ejemplo por OBS),
4. ofrece desactivar los restos de la versión de Ubuntu si los encuentra,
5. activa `systemctl --user enable --now facecam-vcam.service` y corre `facecam-vcam doctor`.

### A mano

```bash
sudo pacman -S --needed base-devel linux-headers      # o los headers de tu kernel
cd packaging/arch && makepkg -si
sudo modprobe v4l2loopback                             # solo esta vez; después carga al arrancar
systemctl --user enable --now facecam-vcam.service
facecam-vcam doctor
```

### Arranque automático según el escritorio

| Escritorio | Qué hacer |
|---|---|
| KDE Plasma, GNOME, Hyprland con **uwsm** | nada: el servicio arranca con `graphical-session.target` |
| Hyprland sin uwsm | `exec-once = systemctl --user start facecam-vcam.service` en `hyprland.conf` |
| sway | `exec systemctl --user start facecam-vcam.service` en `~/.config/sway/config` |
| GNOME | para ver el ícono: `sudo pacman -S gnome-shell-extension-appindicator` y activala |

El demonio **no habla con el compositor**: solo usa D-Bus y `/dev/video*`. Por eso funciona igual
en cualquier compositor Wayland (y en X11). La bandeja aparece en cuanto el panel publica
`org.kde.StatusNotifierWatcher`, aunque el demonio haya arrancado antes.

## Uso

- **Clic izquierdo** en el ícono: inicia o detiene la cámara virtual.
- **Clic derecho**: estado, cámara y modo en uso, *Reiniciar dispositivo virtual…* (pide
  contraseña con polkit), *Recargar configuración*, *Abrir log de ffmpeg*, *Abrir configuración*, *Salir*.
- Colores del ícono: 🟢 transmitiendo · 🟡 iniciando · ⚪ detenida/sin cámara · 🔴 error.
- Con `auto_start = true` (por defecto) empieza a transmitir apenas enchufás la cámara.

En el navegador o en Zoom elegí **«Facecam Virtual»**, no la Facecam directa.

```text
facecam-vcam [run] [--no-tray]   demonio (lo que corre el servicio)
facecam-vcam start|stop|toggle   controla el demonio
facecam-vcam status              estado (código de salida 0 = transmitiendo)
facecam-vcam reload              recarga config.toml (o: systemctl --user reload facecam-vcam)
facecam-vcam reload-loopback     recrea /dev/video10 vía polkit
facecam-vcam list                dispositivos detectados y sus rutas /dev/v4l/by-id
facecam-vcam formats [DISP]      formatos, resoluciones y fps que ofrece la cámara
facecam-vcam doctor              diagnóstico completo
facecam-vcam config [--init]     muestra o crea ~/.config/facecam-vcam/config.toml
facecam-vcam waybar              JSON para un módulo custom de waybar
```

### Atajo de teclado

```ini
# Hyprland
bind = SUPER SHIFT, C, exec, facecam-vcam toggle
# sway
bindsym $mod+Shift+c exec facecam-vcam toggle
```

### Waybar

El módulo `tray` de waybar ya muestra el ícono con su menú. Si además querés un indicador con
el tiempo de transmisión, copiá el bloque de
[`packaging/waybar/config.jsonc`](packaging/waybar/config.jsonc) (instalado en
`/usr/share/doc/facecam-vcam/waybar.jsonc`).

## Configuración

`~/.config/facecam-vcam/config.toml` (créalo con `facecam-vcam config --init`). Lo más común:

```toml
auto_start = true

[camera]
device = "auto"          # o fijo: /dev/v4l/by-id/usb-Elgato_..._video-index0
input_format = "auto"    # nv12 | yuyv422 | uyvy422 | mjpeg
width = 1920
height = 1080
framerate = 30

[output]
width = 0                # 0 = igual a la captura. Ej.: capturar 4K y entregar 1080p
height = 0
```

Ejemplos con la **Facecam 4K**:

- 1080p60 sin compresión: `width = 1920`, `height = 1080`, `framerate = 60`.
- 4K: `width = 3840`, `height = 2160`. Si la cámara ofrece 4K30 solo en MJPEG, `auto` lo elige
  solo y ffmpeg lo decodifica (usa CPU). Con `facecam-vcam formats` ves qué ofrece tu unidad.
- Capturar en 4K y entregar 1080p (encuadre más nítido): `[output] width = 1920`, `height = 1080`.

Después de editar: `facecam-vcam reload`.

El nombre y el número del dispositivo virtual se definen en
`/usr/lib/modprobe.d/facecam-vcam.conf`. Para cambiarlos, copiá ese archivo a
`/etc/modprobe.d/facecam-vcam.conf` (tiene prioridad), editalo y usá
*Reiniciar dispositivo virtual*. Si también usás la cámara virtual de **OBS**, ahí mismo hay
un ejemplo con `devices=2`.

## Archivos que instala el paquete

| Ruta | Para qué |
|---|---|
| `/usr/bin/facecam-vcam` | el programa |
| `/usr/lib/systemd/user/facecam-vcam.service` | servicio de usuario |
| `/usr/lib/modprobe.d/facecam-vcam.conf` | `video_nr=10 card_label="Facecam Virtual" exclusive_caps=1` |
| `/usr/lib/modules-load.d/facecam-vcam.conf` | carga `v4l2loopback` al arrancar |
| `/usr/lib/facecam-vcam/reload-v4l2loopback` + política polkit | recrear el dispositivo sin terminal |
| `/usr/share/applications/facecam-vcam.desktop` | lanzador |

Por usuario: `~/.config/facecam-vcam/config.toml` y `~/.local/state/facecam-vcam/ffmpeg.log`.
El log del demonio va al journal: `journalctl --user -u facecam-vcam -f`.

## Problemas comunes

Empezá siempre por `facecam-vcam doctor`.

- **«el módulo v4l2loopback no está compilado para el kernel actual»**: faltan los headers del
  kernel que estás usando o actualizaste el kernel y no reiniciaste. Instalá `linux-headers`
  (o `linux-zen-headers`, etc.), corré `sudo dkms autoinstall` y reiniciá.
- **Chrome no muestra la cámara virtual**: hace falta `exclusive_caps=1` y que el demonio esté
  transmitiendo. Con `exclusive_caps=1` el dispositivo solo aparece como cámara mientras recibe video.
- **Apps que usan la cámara por PipeWire/portal** (Firefox con `media.webrtc.camera.allow-pipewire`,
  OBS con «Cámara PipeWire»): si «Facecam Virtual» no aparece, arrancá la transmisión primero y
  reiniciá WirePlumber: `systemctl --user restart wireplumber`. Las apps que abren `/dev/video*`
  directamente (Chrome por defecto, Zoom, Discord) no tienen este problema.
- **«Device or resource busy»**: otra app abrió la Facecam directamente (o quedó corriendo la
  versión vieja de Ubuntu). Cerrala; el demonio reintenta solo.
- **La cámara negocia solo 480 Mbps**: está en un puerto USB 2. La Facecam necesita USB 3 (puerto azul) y
  conviene usar el cable original.
- **No veo el ícono**: GNOME necesita la extensión AppIndicator; en Hyprland/sway, el módulo `tray`
  de waybar. Sin bandeja todo sigue funcionando: usá `facecam-vcam toggle` o el módulo de waybar.
- **«Reiniciar dispositivo virtual» no pide contraseña**: falta un agente polkit en tu sesión
  (Hyprland: `hyprpolkitagent`; sway: `polkit-gnome` o `lxqt-policykit`).
- **Se ve verde o con rayas**: forzá otro formato, por ejemplo `input_format = "yuyv422"` o `"mjpeg"`.

## Desinstalar

```bash
./uninstall.sh
```

## Desarrollo

```bash
cargo test
cargo clippy --all-targets
RUST_LOG=debug cargo run -- run      # demonio en primer plano
cargo run -- doctor
```

Estructura:

```text
src/main.rs     CLI, doctor, formats, list, waybar
src/daemon.rs   supervisor: hot-plug, reintentos, estados, notificaciones
src/stream.rs   proceso ffmpeg (argumentos, log, apagado ordenado)
src/v4l2.rs     detección por sysfs + ioctls V4L2 (QUERYCAP, ENUM_FMT/FRAMESIZES/FRAMEINTERVALS)
src/tray.rs     bandeja StatusNotifierItem (ksni)
src/icon.rs     íconos dibujados en tiempo de ejecución
src/ipc.rs      socket de control en $XDG_RUNTIME_DIR
src/notify.rs   notificaciones org.freedesktop.Notifications
packaging/      PKGBUILD, systemd, modprobe, polkit, desktop, waybar
```

## Créditos

Idea y flujo original: [Aaronontheweb/ubuntu-elgato-facecam](https://github.com/Aaronontheweb/ubuntu-elgato-facecam) (MIT).
Licencia MIT, ver [LICENSE](LICENSE).
